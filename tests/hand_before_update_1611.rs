//! Issue 1611 (docs/design/queue-ready.md section 17): before makibad updates a head because of a
//! landing, it asks the gate whether only the person's own merge on GitHub passes it. If so the
//! hand-merge request is written and the head is left alone; otherwise, without a merge queue, or
//! with a merge hold, the head is updated as before. Whatever happens to the pull request while the
//! gate reads wins over the request.
//!
//! The world is the one of `tests/queue_ready_hand_request.rs` (repeated here since a declared test
//! cannot change after its test commit), with what the gate reads too: the project's origin names
//! the repository (rewritten to the local one), origin publishes `refs/pull/<n>/head`, the
//! stand-in's `gh pr view` names the base, and the run has a passed diff review of its head. The
//! gate's own read of the pull request waits while the file `hold-gate` of its folder exists. The
//! mode is `acceptance`. No network.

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
/// Forty intervals of the PR watch (`MAKIBA_PRWATCH_INTERVAL_MS`).
const FORTY_INTERVALS: Duration = Duration::from_millis(2000);
const READY: &str = "can be queued";
const ASKED: &str = "A hand-merge request";
const SHARED: &str = "docs/shared.md";

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo github.com/<o>/<r> --json ...: the pull request of the folder pr-<n> of the
# repository's folder. gh api graphql ... -f owner=<o> -f name=<r> -F number=<n>: the same in
# data.repository.pullRequest. gh api graphql ... -F n<i>=<n> ...: each in data.repository.p<i>.
# A pull request is OPEN at the head of its branch at origin (the files origin and branch), with
# the merge state of the file status, in the merge queue while the file queued exists, and MERGED
# with the merge commit of the file merged (and the head of the file merged-head) once it exists.
# The queue timeline of an open pull request is the file timeline (its JSON items), else empty.
# isMergeQueueEnabled is the content of the file queue-enabled; no file, no field.
# gh api --paginate repos/<o>/<r>/...: the CI reads of a head, all passed and finished. Every call
# is logged whole, one line, in the repository's folder (calls). The gate's read (url,baseRefName)
# touches gate-reached and, while hold-gate exists, waits before it answers what it read first.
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
  enabled=
  if [ -e "$f/queue-enabled" ]; then enabled="\"isMergeQueueEnabled\":$(cat "$f/queue-enabled"),"; fi
  printf '{%s"url":"https://github.com/%s/pull/%s","baseRefName":"main","number":%s,"state":"OPEN","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"%s","isDraft":false,"isInMergeQueue":%s,"mergeQueueEntry":%s,"timelineItems":{"nodes":[%s]}}' \
    "$enabled" "$repo" "$1" "$1" "$head" "$(cat "$f/status")" "$q" "$e" "$(cat "$f/timeline" 2>/dev/null)"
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
    case "$all" in
      *url,baseRefName*)
        f="$dir/pr-$num"
        touch "$f/gate-reached"
        # The loop's bound is only a hang watchdog.
        n=0
        while [ -e "$f/hold-gate" ] && [ $n -lt 1200 ]; do sleep 0.05; n=$((n+1)); done
        touch "$f/gate-answered" ;;
    esac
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
            // makibad's own merge request is not what these cases are about.
            std::env::set_var("MAKIBA_AUTO_MERGE_AFTER_MS", "86400000");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "10");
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

/// One run of the world: its task and branch.
struct Run {
    task: String,
    branch: String,
}

/// One project, its repository and origin, its runs, and (once started) a makibad of its own.
struct World {
    state: PathBuf,
    /// The project's repository (`$MAKIBA_REPOS_DIR/<slug>`).
    repo: PathBuf,
    origin: PathBuf,
    /// A clone of origin that lands commits on its `main`.
    author: PathBuf,
    slug: String,
    /// `o/<slug>`.
    name: String,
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
        // makiba's own check paths (Issue 2275): `tools/` in `.github/check-paths`, in the base.
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/check-paths"), "tools/\n").unwrap();
        git(&repo, &["add", ".github/check-paths"]);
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
        let url = format!("https://github.com/o/{slug}");
        git(&repo, &["remote", "set-url", "origin", &url]);
        git(
            &repo,
            &[
                "config",
                &format!("url.{}.insteadOf", origin.display()),
                &url,
            ],
        );
        git(&repo, &["fetch", "-q", "origin"]);
        let author = top.join("author");
        git(
            &top,
            &[
                "clone",
                "-q",
                &origin.to_string_lossy(),
                &author.to_string_lossy(),
            ],
        );
        let state = top.join("state");
        std::fs::create_dir_all(&state).unwrap();
        World {
            state,
            repo,
            origin,
            author,
            slug: slug.to_string(),
            name: format!("o/{slug}"),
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

    /// The run `<slug>-<name>`: its worktree from the project's `main` (M0), one commit writing
    /// `text` to `path`, its branch and `refs/pull/<pr>/head` at origin, the run `review` with its
    /// code launch and a passed diff review of that head, and its pull request `pr` recorded there,
    /// read `CLEAN`, on a base with a merge queue as `queue` says. The run and the head.
    fn fork(&self, name: &str, pr: i64, path: &str, text: &str, queue: bool) -> (Run, String) {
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
        let head = commit_in(&worktree, path, text);
        git(
            &self.origin,
            &[
                "fetch",
                "-q",
                &worktree.to_string_lossy(),
                &format!("{branch}:refs/heads/{branch}"),
                &format!("{branch}:refs/pull/{pr}/head"),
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
        let review = json!({"ok": true, "result": {"kind": "diff", "verdict": "passed",
            "head": head, "reader": "codex", "round": 1,
            "findings": {"blocker": 0, "major": 0, "minor": 0}}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![makiba::spec::worker_agent_id(&task), review.to_string()],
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
        std::fs::write(answers.join("queue-enabled"), queue.to_string()).unwrap();
        prwatch::register(&w, "pr_opened", &task, &self.name, pr, &head).unwrap();
        (Run { task, branch }, head)
    }

    /// The secretary's call of the door's `merge` verb.
    fn merge(&self, args: Value) -> Value {
        let w = self.writer();
        let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        door.handle(Some(&key), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The hand-merge requests that wait: head and cause.
    fn waiting(&self) -> Vec<(String, String)> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT json_extract(context_json, '$.head'), json_extract(context_json, '$.cause')
                 FROM pending WHERE kind = 'merge' AND status = 'escalated'
                   AND json_extract(context_json, '$.hand') = 1 ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// How many membership reads the stand-in was asked for.
    fn membership_reads(&self) -> usize {
        let calls = self.answers(1).parent().unwrap().join("calls");
        std::fs::read_to_string(calls)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("-F n0="))
            .count()
    }

    /// The stand-in reads the merge state of `pr` as `status`.
    fn status(&self, pr: i64, status: &str) {
        std::fs::write(self.answers(pr).join("status"), status).unwrap();
    }

    /// A landing on origin's `main` writing `text` to `path`; its id.
    fn land(&self, path: &str, text: &str) -> String {
        git(&self.author, &["checkout", "-q", "main"]);
        git(&self.author, &["pull", "-q", "--ff-only", "origin", "main"]);
        let id = commit_in(&self.author, path, text);
        git(&self.author, &["push", "-q", "origin", "main"]);
        id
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

    /// Every event `kind`: its id and payload, oldest first.
    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .unwrap()
        .map(|row| {
            let (id, p) = row.unwrap();
            (
                id,
                serde_json::from_str(&p.unwrap_or_default()).unwrap_or(Value::Null),
            )
        })
        .collect()
    }

    /// The `queue_readiness` events of `head`: id and payload.
    fn readiness_of(&self, head: &str) -> Vec<(i64, Value)> {
        self.events("queue_readiness")
            .into_iter()
            .filter(|(_, p)| p["head_oid"].as_str() == Some(head))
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

    /// How many notices contain every one of `parts`.
    fn told(&self, parts: &[&str]) -> usize {
        self.notices()
            .iter()
            .filter(|n| parts.iter().all(|p| n.contains(p)))
            .count()
    }

    /// The `update` commands of `task`: actor, status and args.
    fn updates_of(&self, task: &str) -> Vec<(String, String, Value)> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT actor, status, args_json FROM commands WHERE verb = 'update'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([task], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(Value::Null),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// The head of `branch` at origin.
    fn origin_head(&self, branch: &str) -> String {
        git(
            &self.origin,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        )
    }

    /// Wait until `done` holds, or panic with what makibad wrote.
    fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        let until = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what} not seen after {WAIT:?}; queue_readiness: {:?}; notices: {:#?}",
                self.events("queue_readiness"),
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

/// A code change with no declared test: under `acceptance` only the person's merge passes it.
const CODE: &str = "app/run.sh";
const CHECK: (&str, &str) = ("tools/check.py", "print('checked')\n");

/// Wait for makibad's update of `run`, and the reason of the decision that asked for it.
fn updated(w: &World, run: &Run, head: &str) -> String {
    w.until("makibad's update", |w| !w.updates_of(&run.task).is_empty());
    let updates = w.updates_of(&run.task);
    assert_eq!(updates[0].0, "makibad", "{updates:?}");
    let asked = updates[0].2["readiness"].as_i64();
    w.readiness_of(head)
        .into_iter()
        .find(|(id, _)| Some(*id) == asked)
        .map(|(_, p)| p["reason"].as_str().unwrap().to_string())
        .unwrap()
}

/// No hand-merge request was ever written.
fn never_asked(w: &World) {
    assert_eq!(w.waiting(), Vec::<(String, String)>::new());
    assert_eq!(w.told(&[ASKED]), 0, "{:#?}", w.notices());
}

/// The head only the person can merge is not updated: the request is written instead, once.
#[test]
fn a_landing_asks_for_the_merge_instead_of_updating() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("ha");
    let (one, h1) = w.fork("one", 1, CODE, "echo one\n", true);
    w.land(CHECK.0, CHECK.1);
    w.start();
    w.until("the request, or an update", |w| {
        !w.waiting().is_empty() || !w.updates_of(&one.task).is_empty()
    });
    std::thread::sleep(FORTY_INTERVALS);
    assert!(
        w.updates_of(&one.task).is_empty(),
        "{:?}",
        w.updates_of(&one.task)
    );
    assert_eq!(w.origin_head(&one.branch), h1, "origin's branch moved");
    assert_eq!(w.readiness_of(&h1), Vec::<(i64, Value)>::new());
    assert_eq!(w.waiting(), vec![(h1.clone(), "no_test".to_string())]);
    assert_eq!(w.told(&[ASKED]), 1, "{:#?}", w.notices());
    assert_eq!(w.events("acceptance_gate").len(), 1);
    w.stop();
}

/// A head the gate allows (documents only) is updated as before, and the gate leaves no record.
#[test]
fn a_head_the_gate_allows_is_updated() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("hb");
    let (one, h1) = w.fork("one", 1, SHARED, &shared(&[(2, "one")]), true);
    w.land(CHECK.0, CHECK.1);
    w.start();
    assert_eq!(updated(&w, &one, &h1), "checks_changed");
    never_asked(&w);
    assert_eq!(w.events("acceptance_gate").len(), 0);
    w.stop();
}

/// Without a merge queue nothing else tests the combination: updated as before.
#[test]
fn without_a_merge_queue_the_head_is_updated() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("hc");
    let (one, h1) = w.fork("one", 1, CODE, "echo one\n", false);
    w.start();
    let ready = format!("{}#1 at {} {READY}", w.name, short(&h1));
    w.until("told ready", |w| w.told(&[&ready]) > 0);
    // The read that says there is no queue has long been taken in.
    w.until("a membership read", |w| w.membership_reads() > 0);
    std::thread::sleep(FORTY_INTERVALS);
    w.land(CHECK.0, CHECK.1);
    assert_eq!(updated(&w, &one, &h1), "checks_changed");
    never_asked(&w);
    w.stop();
}

/// A merge hold: makibad asks nobody on its own, and updates as before.
#[test]
fn a_held_head_is_updated() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("hd");
    let (one, h1) = w.fork("one", 1, CODE, "echo one\n", true);
    w.merge(json!({"action": "hold", "repo": w.name, "pr": 1, "reason": "another goes first"}));
    w.land(CHECK.0, CHECK.1);
    w.start();
    assert_eq!(updated(&w, &one, &h1), "checks_changed");
    never_asked(&w);
    assert_eq!(w.events("acceptance_gate").len(), 0);
    w.stop();
}

/// A world whose gate is held at its read of the pull request, reached because of a landing.
fn held_gate(slug: &str) -> (World, Run, String) {
    let mut w = World::new(slug);
    let (one, h1) = w.fork("one", 1, CODE, "echo one\n", true);
    w.land(CHECK.0, CHECK.1);
    std::fs::write(w.answers(1).join("hold-gate"), "").unwrap();
    w.start();
    w.until("the gate at its read", |w| {
        w.answers(1).join("gate-reached").exists() || !w.updates_of(&one.task).is_empty()
    });
    assert!(
        w.answers(1).join("gate-reached").exists(),
        "the gate was not asked"
    );
    (w, one, h1)
}

/// Let the held gate answer, and give it time to end.
fn release(w: &World) {
    std::fs::remove_file(w.answers(1).join("hold-gate")).unwrap();
    w.until("the gate's answer", |w| {
        w.answers(1).join("gate-answered").exists()
    });
    std::thread::sleep(FORTY_INTERVALS);
}

/// A conflict decided while the gate reads wins, also once its update has failed.
#[test]
fn a_conflict_decided_while_the_gate_reads_wins() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut w, one, h1) = held_gate("he");
    w.land(CODE, "echo main\n");
    w.status(1, "DIRTY");
    w.until("the update for the conflict, ended", |w| {
        w.updates_of(&one.task)
            .first()
            .is_some_and(|u| u.1 != "accepted")
    });
    assert_eq!(updated(&w, &one, &h1), "conflict");
    assert_eq!(
        w.origin_head(&one.branch),
        h1,
        "a conflicting update pushed"
    );
    release(&w);
    never_asked(&w);
    w.stop();
}

/// A run abandoned while the gate reads is asked about by nobody.
#[test]
fn a_run_abandoned_while_the_gate_reads_gets_no_request() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut w, one, _) = held_gate("hf");
    w.writer()
        .conn()
        .execute(
            "UPDATE runs SET status = 'abandoned',
               completed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE task_id = ?1",
            [&one.task],
        )
        .unwrap();
    release(&w);
    never_asked(&w);
    w.stop();
}
