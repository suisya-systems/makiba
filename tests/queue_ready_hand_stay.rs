//! Issue 587 (docs/design/queue-ready.md section 13): a pull request the person queued by hand in
//! the web UI (an open stay in the merge queue that makibad did not make) is no candidate of queue
//! readiness while its stay is open, as one with a merge act of makibad awaiting its landing is
//! not. makibad does not update it while it is in the queue, neither on a landing that changes
//! what the checks check nor on a `DIRTY` read; once the entry leaves the queue without landing,
//! the head is a candidate again and the landing made during the stay is read then.
//!
//! The world is the one of `tests/queue_overlap.rs` (its fixture, repeated here since a declared
//! test cannot change after its test commit), with a queue timeline read from the file `timeline`
//! of each pull request's folder: `makibad` runs in this process on a state database of its own,
//! with one project whose repository sits under a temporary repositories folder with a local bare
//! `origin`, and one `review` code run whose worktree is its own repository (`run_repo::create`)
//! and whose branch is at origin. Landings are commits pushed to origin's `main` from a clone of
//! its own. `gh` is a stand-in script (`MAKIBA_GH`). No network.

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
/// Forty intervals of the PR watch (`MAKIBA_PRWATCH_INTERVAL_MS`).
const FORTY_INTERVALS: Duration = Duration::from_millis(2000);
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
# The queue timeline of an open pull request is the file timeline (its JSON items), else empty.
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
  printf '{"number":%s,"state":"OPEN","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"%s","isDraft":false,"isInMergeQueue":%s,"mergeQueueEntry":%s,"timelineItems":{"nodes":[%s]}}' \
    "$1" "$head" "$(cat "$f/status")" "$q" "$e" "$(cat "$f/timeline" 2>/dev/null)"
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

    /// The run `<slug>-<name>`: its worktree from the project's `main` (M0), one commit writing the
    /// shared document with line `line` set to `text`, its branch pushed to origin, the run
    /// `review` with its code launch, and its pull request `pr` recorded at that head, read
    /// `CLEAN`. The run and the head.
    fn fork(&self, name: &str, pr: i64, line: usize, text: &str) -> (Run, String) {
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
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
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
        (Run { task, branch }, head)
    }

    /// The person queues `pr` in the web UI: the stand-in reads it in the merge queue, with the
    /// addition on its timeline.
    fn queue(&self, pr: i64) {
        let answers = self.answers(pr);
        std::fs::write(
            answers.join("timeline"),
            r#"{"__typename":"AddedToMergeQueueEvent","createdAt":"2026-11-27T00:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(answers.join("queued"), "").unwrap();
    }

    /// The entry of `pr` leaves the merge queue without landing: the stand-in reads it out of the
    /// queue, with a removal newer than the addition on its timeline.
    fn leave_queue(&self, pr: i64) {
        let answers = self.answers(pr);
        std::fs::write(
            answers.join("timeline"),
            concat!(
                r#"{"__typename":"AddedToMergeQueueEvent","createdAt":"2026-11-27T00:00:00Z"},"#,
                r#"{"__typename":"RemovedFromMergeQueueEvent","createdAt":"2026-11-27T00:01:00Z","#,
                r#""reason":"MANUAL"}"#
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(answers.join("queued"));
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

    /// The payloads of `kind` naming pull request `pr` of this world.
    fn of_pr(&self, kind: &str, pr: i64) -> Vec<Value> {
        self.events(kind)
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| p["pr"].as_i64() == Some(pr))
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

/// The Issue's case: PR 1 is told ready, and the person queues it by hand. While it is in the
/// queue, a landing adds `tools/check.py` (which would make the head `update`, `checks_changed`)
/// and its merge state is read `DIRTY` (which would make it `update`, `conflict`): makibad writes
/// no decision of the head, no `update` command, and leaves origin's branch where it is. Once the
/// entry leaves the queue without landing, the head is judged again and updated for the landing
/// made during the stay.
#[test]
fn a_pull_request_queued_by_hand_is_not_updated_while_it_is_in_the_queue() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("ha");
    let (one, h1) = w.fork("one", 1, 3, "one");
    w.start();
    let ready1 = format!("{}#1 at {} {READY}", w.name, short(&h1));
    w.until("PR 1 told ready", |w| w.told(&[&ready1]) > 0);
    w.queue(1);
    w.until("PR 1 entered the queue", |w| {
        !w.of_pr("merge_queue_entered", 1).is_empty()
    });
    assert!(
        w.of_pr("merge_queue_entered", 1)[0]["attempt"].is_null(),
        "the stay is the person's: {:?}",
        w.of_pr("merge_queue_entered", 1)
    );

    let landing = w.land("tools/check.py", "print('checked')\n");
    std::thread::sleep(FORTY_INTERVALS);
    w.status(1, "DIRTY");
    std::thread::sleep(FORTY_INTERVALS);
    let check_untouched = |w: &World, when: &str| {
        let decided = w.readiness_of(&h1);
        assert_eq!(
            decided.len(),
            1,
            "{when}: only the ready decision: {decided:?}"
        );
        assert_eq!(decided[0].1["verdict"], "ready", "{when}: {decided:?}");
        assert!(
            w.updates_of(&one.task).is_empty(),
            "{when}: no update while queued: {:?}",
            w.updates_of(&one.task)
        );
        assert_eq!(
            w.origin_head(&one.branch),
            h1,
            "{when}: origin's branch moved"
        );
        assert_eq!(
            w.told(&[&format!("{}#1 at {} {NO_LONGER}", w.name, short(&h1))]),
            0,
            "{when}: {:#?}",
            w.notices()
        );
        assert!(
            w.of_pr("merge_dequeued", 1).is_empty(),
            "{when}: the stay is still open: {:?}",
            w.of_pr("merge_dequeued", 1)
        );
    };
    check_untouched(&w, "while queued");

    w.status(1, "CLEAN");
    w.leave_queue(1);
    w.until("PR 1's stay ended", |w| {
        !w.of_pr("merge_dequeued", 1).is_empty()
    });
    w.until("a second decision of PR 1's head", |w| {
        w.readiness_of(&h1).len() > 1
    });
    let decided = w.readiness_of(&h1);
    w.stop();
    assert_eq!(decided.len(), 2, "{decided:?}");
    let (event, d) = &decided[1];
    assert_eq!(d["verdict"], "update", "{d}");
    assert_eq!(d["reason"], "checks_changed", "{d}");
    assert_eq!(d["watched"], true, "{d}");
    assert!(
        d["landings"].as_array().is_some_and(|l| l
            .iter()
            .any(|x| x["sha"].as_str() == Some(landing.as_str()))),
        "the landing {landing} is named: {d}"
    );
    let updates = w.updates_of(&one.task);
    assert!(!updates.is_empty(), "makibad's update after the stay");
    assert_eq!(updates[0].0, "makibad", "{updates:?}");
    assert_eq!(
        updates[0].2["readiness"].as_i64(),
        Some(*event),
        "{updates:?}"
    );
}
