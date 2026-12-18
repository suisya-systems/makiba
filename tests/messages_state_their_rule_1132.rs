//! Issue 1132: the queue notices and deny-base's refusal state their rule, and name no document
//! under `docs/`. (The merge gate's refusal is held by tests/gate_acceptance_approval.rs.)
//!
//! - deny-base's reason for the base's command cites nothing.
//! - The BEHIND sentence of a CI notice, the "can be queued" notice, the hold notice and the notice
//!   that makibad cannot judge name no path under `docs/`; the last one carries the readiness rule
//!   in one sentence, which names every check path of `landing::CHECKS`.
//!
//! The world: as tests/queue_overlap_unknown.rs. `makibad` runs in this process on a state
//! database of its own, per test, with one project whose repository sits under a temporary
//! repositories folder with a local bare `origin`, and `review` code runs whose branches are at
//! origin. `gh` is a stand-in script (`MAKIBA_GH`). The PR watch's budget is 300 ms. No network.
//! The tests of the world run one at a time (one lock), since they share the process's environment.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::worker_denies;
use makiba::daemon::door::issue_key;
use makiba::daemon::landing::CHECKS;
use makiba::daemon::prwatch;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::deny_base;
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
const READY: &str = "can be queued";
/// The file the two pull requests change. Not under `docs/`: the hold notice names it.
const SHARED: &str = "notes/shared.md";
/// The sentence of `ready::RULE_TEXT`, written out so that this file builds without it.
const RULE: &str = "a head is ready when its CI passed, it does not conflict with its base, and \
no landing since the newest base commit it holds changed one of the project's check paths (a file \
under .github/, .makiba/ or tests/common/, the file scripts/acceptance-check.sh, a test setup file \
such as conftest.py, pyproject.toml, package.json or vitest.config.*, or a path the base's \
.github/check-paths or .makiba/check-paths lists), or, where the head itself changes one of these, \
added or changed a file under tests/";

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo github.com/<o>/<r> --json ...: the pull request of the folder pr-<n> of the
# repository's folder. gh api graphql ... -f owner=<o> -f name=<r> -F number=<n>: the same in
# data.repository.pullRequest. gh api graphql ... -F n<i>=<n> ...: each in data.repository.p<i>.
# A pull request is at the head of its branch at origin (the files origin and branch): CLOSED once
# the file closed exists, else OPEN with the merge state of the file status, in the merge queue
# while the file queued exists. gh api --paginate repos/<o>/<r>/...: the CI reads of a head, all
# passed and finished. Every call is logged whole, one line, in the repository's folder (calls).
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
  head=$(git --git-dir="$(cat "$f/origin")" rev-parse --verify "refs/heads/$(cat "$f/branch")") || return 1
  if [ -e "$f/closed" ]; then
    printf '{"number":%s,"state":"CLOSED","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"UNKNOWN","mergeStateStatus":"UNKNOWN","isDraft":false,"isInMergeQueue":false,"mergeQueueEntry":null,"timelineItems":{"nodes":[]}}' \
      "$1" "$head"
    return 0
  fi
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
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "300");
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
    slug: String,
    /// `o/<slug>`.
    name: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl World {
    /// The project `slug` with `main` at one commit holding the shared document.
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
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        World {
            state,
            repo,
            origin,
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

    /// The run `<slug>-<name>`: its worktree from the project's `main`, one commit writing the
    /// shared document with line `line` set to `text`, its branch pushed to origin, the run
    /// `review` with its code launch, and the stand-in's folder of `pr` read `CLEAN`. The run and
    /// the head; its pull request is not recorded yet (`open`).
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
        (Run { task, branch }, head)
    }

    /// The pull request `pr` of `r` recorded at `head`.
    fn open(&self, r: &Run, pr: i64, head: &str) {
        prwatch::register(&self.writer(), "pr_opened", &r.task, &self.name, pr, head).unwrap();
    }

    /// The branch of `r` at origin set to `sha`, a commit origin does not have: `ls-remote`
    /// answers the branch, and a fetch of it fails.
    fn break_branch(&self, r: &Run, sha: &str) {
        let at = self.origin.join("refs/heads").join(&r.branch);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, format!("{sha}\n")).unwrap();
        let listed = git(
            &self.origin,
            &["ls-remote", ".", &format!("refs/heads/{}", r.branch)],
        );
        assert!(listed.starts_with(sha), "{listed}");
    }

    /// The person queues `pr` in the web UI: the stand-in reads it in the merge queue.
    fn queue(&self, pr: i64) {
        std::fs::write(self.answers(pr).join("queued"), "").unwrap();
    }

    /// The person closes `pr` without its merge: the stand-in reads it `CLOSED`.
    fn close(&self, pr: i64) {
        let _ = std::fs::remove_file(self.answers(pr).join("queued"));
        std::fs::write(self.answers(pr).join("closed"), "").unwrap();
    }

    /// makibad started, once its first Resync is handled (`base_resynced`).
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

/// The notices that hold `part`: at least one, and none of them names a path under `docs/`.
fn clean(w: &World, part: &str) -> Vec<String> {
    let found: Vec<String> = w
        .notices()
        .into_iter()
        .filter(|n| n.contains(part))
        .collect();
    assert!(
        !found.is_empty(),
        "no notice holds {part}: {:#?}",
        w.notices()
    );
    for n in &found {
        assert!(!n.contains("docs/"), "a document is named: {n}");
    }
    found
}

#[test]
fn deny_bases_refusal_cites_nothing() {
    let name = worker_denies().commands[0].clone();
    let refusal = deny_base::check(&json!({"tool_input": {"command": name}})).unwrap_err();
    let reason = refusal.reason;
    assert!(reason.contains("no agent role may run it"), "{reason}");
    for cited in ["spec section", "docs/"] {
        assert!(!reason.contains(cited), "{cited} is cited: {reason}");
    }
}

/// PR 2 is behind its base and read against PR 1, queued, whose fetch keeps failing: makibad
/// cannot judge it. Once PR 1 is closed, PR 2 is told ready.
#[test]
fn the_notices_name_no_document_and_the_hand_judging_one_carries_the_rule() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("na");
    let (one, _) = w.fork("one", 1, 3, "one");
    // Pushed before PR 1's branch is broken: origin takes no push while one of its refs names a
    // commit it does not have.
    let (two, h2) = w.fork("two", 2, 9, "two");
    std::fs::write(w.answers(2).join("status"), "BEHIND").unwrap();
    let missing = "1234567890abcdef1234567890abcdef12345678";
    w.break_branch(&one, missing);
    w.queue(1);
    w.open(&one, 1, missing);
    w.start();
    w.until("PR 1 entered the queue", |w| {
        !w.of_pr("merge_queue_entered", 1).is_empty()
    });

    w.open(&two, 2, &h2);
    w.until("PR 2 judged unknown and told behind", |w| {
        w.told("cannot judge whether") > 0 && w.told("(BEHIND)") > 0
    });
    w.close(1);
    w.until("PR 2 told ready", |w| w.told(READY) > 0);

    clean(&w, "(BEHIND)");
    clean(&w, READY);
    let hand = clean(&w, "cannot judge whether");
    for n in &hand {
        assert!(n.contains(RULE), "the rule is not stated: {n}");
    }
    for check in CHECKS {
        assert!(RULE.contains(check), "the rule leaves out {check}");
    }
}

/// PR 2 conflicts with PR 1, which the person queued, and is held.
#[test]
fn the_hold_notice_names_no_document() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("nb");
    let (one, h1) = w.fork("one", 1, 3, "one");
    w.queue(1);
    w.open(&one, 1, &h1);
    w.start();
    w.until("PR 1 entered the queue", |w| {
        !w.of_pr("merge_queue_entered", 1).is_empty()
    });

    let (two, h2) = w.fork("two", 2, 3, "two");
    w.open(&two, 2, &h2);
    w.until("PR 2 held", |w| w.told("is held from the merge queue") > 0);
    clean(&w, "is held from the merge queue");
}
