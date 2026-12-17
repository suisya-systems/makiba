//! Issue 919 (docs/design/auto-merge.md section 2): makibad's own merge request (Issue 844) counts
//! a head's `queue_readiness` `ready` only once this makibad process wrote it, or a reading of this
//! process covered it. After a restart, a `ready` record of the process before may be stale: a
//! landing made while makibad was down may revoke it. makibad does not ask for that head's merge
//! before the PR watch of the new process has judged it again.
//!
//! The world is the one of `tests/queue_ready_watch.rs` (its fixture, repeated here since a
//! declared test cannot change after its test commit): makibad in this process on a state database
//! of its own, one project with a local bare `origin`, one `review` code run, and a stand-in for the
//! GitHub CLI. The stand-in answers CI passed only for the heads listed in the case's `passed`
//! file (others pending), and marks the merge gate's own read (`gh pr view <n> --repo <r> --json
//! number,url,baseRefName,headRefOid`, made only by the door's `merge` verb) with a file `asked`
//! once `armed` exists (the test arms it for the restarted makibad only), then holds that call
//! while `hold-gate` exists. So `asked` is the restarted makibad's merge request reaching the gate,
//! before anything of it is recorded; the head it named is read from its command once the gate is
//! let go.
//!
//! The PR watch's state read (`--json state,...`) is held while `hold-state` exists (marked by
//! `state-held`). While it is held, the readiness of the new process cannot read or decide the
//! head (a reader starts and a decision is written only on a merge state read by this process), so
//! makibad's own request in that window can only stand on the record of the process before.
//! The process before never asks: a hold of the head (`merge_held`, section 4) stands while it
//! runs, and is lifted while makibad is down.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
/// The set time of makibad's own request (`MAKIBA_AUTO_MERGE_AFTER_MS`).
const AFTER: Duration = Duration::from_millis(1500);
/// Ten intervals of the PR watch (`MAKIBA_PRWATCH_INTERVAL_MS`).
const TEN_INTERVALS: Duration = Duration::from_millis(500);

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo <o>/<r> --json ...: OPEN, the head of the branch at origin (the files
# origin and branch of pr-<n> in the repository's folder) and the merge state of the file status
# there; the gate's read (--json number,url,baseRefName,headRefOid) first touches asked (once
# armed exists) and waits while hold-gate exists; the state read (--json state,...) touches
# state-held and waits while hold-state exists. gh api --paginate repos/<o>/<r>/...: the CI reads of a head, passed and
# finished for a head listed in passed, pending otherwise. Every call is logged whole, one line,
# in the repository's folder (calls).
all="$*"
repo=; num=; fields=
case "$1 $2" in
  "pr view")
    num=$3; shift 3
    while [ $# -gt 0 ]; do
      case "$1" in
        --repo) repo=${2#github.com/}; shift 2 ;;
        --json) fields=$2; shift 2 ;;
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
case "$repo" in ?*/?*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
dir="$FAKE_GH_DIR/${repo%%/*}_${repo#*/}"
mkdir -p "$dir"
echo "$all" >> "$dir/calls"
case "$all" in
  "pr view"*)
    f="$dir/pr-$num"
    if [ "$fields" = "number,url,baseRefName,headRefOid" ]; then
      if [ -e "$dir/armed" ]; then : > "$dir/asked"; fi
      while [ -e "$dir/hold-gate" ]; do sleep 0.05; done
    fi
    case "$fields" in state,*)
      if [ -e "$dir/hold-state" ]; then
        : > "$dir/state-held"
        while [ -e "$dir/hold-state" ]; do sleep 0.05; done
      fi ;;
    esac
    if [ ! -e "$f/origin" ]; then echo "not found" >&2; exit 1; fi
    head=$(git --git-dir="$(cat "$f/origin")" rev-parse --verify "refs/heads/$(cat "$f/branch")") || exit 1
    printf '{"number":%s,"url":"https://github.com/%s/pull/%s","baseRefName":"main","state":"OPEN","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"%s","isDraft":false}\n' "$num" "$repo" "$num" "$head" "$(cat "$f/status")" ;;
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if grep -qx "$oid" "$dir/passed" 2>/dev/null; then
      echo '{"name":"ci","status":"completed","conclusion":"success"}'
    else
      echo '{"name":"ci","status":"in_progress","conclusion":null}'
    fi ;;
  */status*) ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if grep -qx "$oid" "$dir/passed" 2>/dev/null; then echo completed; else echo in_progress; fi ;;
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
            std::env::set_var("MAKIBA_AUTO_MERGE_AFTER_MS", AFTER.as_millis().to_string());
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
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

/// One project, its repository and origin, one `review` code run with its pull request recorded,
/// and (once started) a makibad of its own.
struct World {
    state: PathBuf,
    /// The project's repository (`$MAKIBA_REPOS_DIR/<slug>`).
    repo: PathBuf,
    origin: PathBuf,
    /// A clone of origin that lands commits on its `main`.
    author: PathBuf,
    worktree: PathBuf,
    /// The stand-in's folder of this repository.
    answers: PathBuf,
    task: String,
    branch: String,
    /// `o/<slug>`.
    name: String,
    pr: i64,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl World {
    /// The project `slug` with `main` at one commit holding `shared.txt` (`base`).
    fn new(slug: &str, pr: i64) -> World {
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
        let task = format!("{slug}-task");
        let branch = format!("makiba/{task}");
        let worktree = home.join("workers").join(slug).join(&task);
        let name = format!("o/{slug}");
        let answers = home.join("answers").join(name.replace('/', "_"));
        std::fs::create_dir_all(&answers).unwrap();
        World {
            state,
            repo,
            origin,
            author,
            worktree,
            answers,
            task,
            branch,
            name,
            pr,
            stop: Arc::new(AtomicBool::new(false)),
            daemon: None,
        }
    }

    /// A landing on origin's `main` writing `text` to `path`; its id.
    fn land(&self, path: &str, text: &str) -> String {
        git(&self.author, &["pull", "-q", "--ff-only", "origin", "main"]);
        let id = commit_in(&self.author, path, text);
        git(&self.author, &["push", "-q", "origin", "main"]);
        id
    }

    /// The stand-in answers CI passed for `head` from now on.
    fn pass_ci(&self, head: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.answers.join("passed"))
            .unwrap();
        writeln!(f, "{head}").unwrap();
    }

    /// Whether makibad's merge request reached the gate (the stand-in's mark).
    fn asked(&self) -> bool {
        self.answers.join("asked").exists()
    }

    /// The gate's read waits until `release_gate`.
    fn hold_gate(&self) {
        std::fs::write(self.answers.join("hold-gate"), "").unwrap();
    }

    fn release_gate(&self) {
        let _ = std::fs::remove_file(self.answers.join("hold-gate"));
    }

    /// The run's worktree from the project's `main`, one commit writing `text` to `path`, its
    /// branch pushed to origin, the run `review` with its code launch, and the pull request
    /// recorded at that head with the stand-in reading `status` and CI passed for that head. The
    /// head.
    fn fork(&self, path: &str, text: &str, status: &str) -> String {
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
        let answers = self.answers.join(format!("pr-{}", self.pr));
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(
            answers.join("origin"),
            self.origin.to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::fs::write(answers.join("branch"), &self.branch).unwrap();
        std::fs::write(answers.join("status"), status).unwrap();
        self.pass_ci(&head);
        prwatch::register(&w, "pr_opened", &self.task, &self.name, self.pr, &head).unwrap();
        head
    }

    /// makibad started, once its first Resync is handled (`base_resynced`), so the door's writes
    /// cannot race its start writes (Issue 181).
    fn start(&mut self) {
        let (dir, flag) = (self.state.clone(), self.stop.clone());
        let before = self.count("base_resynced");
        self.daemon = Some(std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)
        }));
        let until = Instant::now() + WAIT;
        while self.count("base_resynced") <= before {
            assert!(
                Instant::now() < until,
                "makibad did not handle its first Resync"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn read(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    fn count(&self, kind: &str) -> i64 {
        self.read()
            .and_then(|c| {
                c.query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                    r.get(0)
                })
                .ok()
            })
            .unwrap_or(0)
    }

    /// The payloads of every `queue_readiness`, oldest first.
    fn readiness(&self) -> Vec<Value> {
        let c = self.read().unwrap();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = 'queue_readiness' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap().unwrap_or_default()).unwrap_or(Value::Null))
            .collect()
    }

    /// The `queue_readiness` payloads of `head`.
    fn readiness_of(&self, head: &str) -> Vec<Value> {
        self.readiness()
            .into_iter()
            .filter(|p| p["head_oid"].as_str() == Some(head))
            .collect()
    }

    /// The head of the branch at origin.
    fn origin_head(&self) -> String {
        git(
            &self.origin,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{}", self.branch),
            ],
        )
    }

    /// Wait until `done` holds, or panic with what makibad wrote.
    fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        let until = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what} not seen after {WAIT:?}; queue_readiness: {:?}; asked: {}",
                self.readiness(),
                self.asked()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // A request held in the gate's read is let go, so makibad's threads end.
        self.release_gate();
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }

    /// The heads of makibad's own merge requests the door recorded, oldest first.
    fn makibad_requests(&self) -> Vec<String> {
        let Some(c) = self.read() else {
            return Vec::new();
        };
        let mut q = c
            .prepare(
                "SELECT json_extract(args_json, '$.head') FROM commands
                 WHERE actor = 'makibad' AND verb = 'merge' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .map(|h| h.unwrap().unwrap_or_default())
            .collect()
    }

    /// An event of the secretary's `merge` hold or lift of the pull request at `head`, as the
    /// door writes it.
    fn hold_event(&self, kind: &str, head: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let payload = json!({"repo": self.name, "pr": self.pr, "head": head,
                             "task_id": self.task, "reason": "the test", "by": "secretary"});
        w.append_event(&NewEvent {
            kind,
            actor: Some("secretary"),
            payload: Some(&payload),
            run_task_id: Some(&self.task),
            ..Default::default()
        })
        .unwrap();
    }

    /// `dispatcher.heartbeat_at`.
    fn heartbeat(&self) -> Option<String> {
        self.read()?
            .query_row(
                "SELECT heartbeat_at FROM dispatcher WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .ok()
            .flatten()
    }

    /// makibad stopped (it never asked: the hold stood), the hold of `head` lifted, `between` run
    /// while it is down, the set time passed since, and makibad started again on the same state
    /// with the gate's read held, the mark armed and its state read held. Returns once the held
    /// state read is reached and a heartbeat written after it: makibad's loop writes one about
    /// ten seconds after its start, on a tick after the PR watch's and the auto-merge's passes,
    /// so about a hundred of those passes ran with the state read held.
    fn restart(&mut self, head: &str, between: impl FnOnce(&World)) {
        self.stop();
        assert!(
            self.makibad_requests().is_empty(),
            "the process before asked: {:?}",
            self.makibad_requests()
        );
        self.hold_event("merge_hold_lifted", head);
        between(self);
        std::thread::sleep(AFTER + Duration::from_millis(500));
        self.hold_gate();
        std::fs::write(self.answers.join("armed"), "").unwrap();
        std::fs::write(self.answers.join("hold-state"), "").unwrap();
        self.stop = Arc::new(AtomicBool::new(false));
        self.start();
        self.until("the restarted makibad's state read", |w| {
            w.answers.join("state-held").exists()
        });
        let beat = self.heartbeat();
        self.until("a heartbeat with the state read held", |w| {
            w.heartbeat() != beat
        });
    }

    /// The state read of the restarted makibad is let go.
    fn release_state(&self) {
        let _ = std::fs::remove_file(self.answers.join("hold-state"));
    }

    /// makibad judges the pull request's head ready while the secretary's hold of that head
    /// stands, so it does not ask for it (docs/design/auto-merge.md section 4). The head.
    fn ready_then_down(&mut self, slug_file: &str) -> String {
        let first = self.fork(slug_file, "x\n", "CLEAN");
        self.hold_event("merge_held", &first);
        self.start();
        self.until("the first head told ready", |w| {
            w.readiness_of(&first)
                .iter()
                .any(|p| p["verdict"] == "ready")
        });
        first
    }

    /// The gate let go, the heads makibad's requests named once one is recorded.
    fn requested_heads(&self) -> Vec<String> {
        self.release_gate();
        self.until("makibad's request recorded", |w| {
            !w.makibad_requests().is_empty()
        });
        self.makibad_requests()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A head told ready by the process before, a landing that changes a check made while makibad
/// was down and the set time passed: the restarted makibad does not ask for that head's merge
/// while its PR watch has not read the head, nor once it judged it again (`update`); the new head,
/// told ready by this process, is asked for.
#[test]
fn a_stale_ready_record_is_not_asked_for_before_the_head_is_judged_again() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("ra", 4);
    let first = w.ready_then_down("a.txt");
    w.restart(&first, |w| {
        w.land("tools/check.py", "print('checked')\n");
    });
    assert!(
        !w.asked(),
        "makibad asked for the merge of {first} on a ready record of the process before, \
         before its PR watch read the head; queue_readiness: {:?}",
        w.readiness()
    );
    w.release_state();
    w.until("the first head judged again", |w| {
        w.asked()
            || w.readiness_of(&first)
                .iter()
                .any(|p| p["verdict"] == "update")
    });
    assert!(!w.asked(), "makibad asked before the update of {first}");
    let decided = w.readiness_of(&first);
    assert_eq!(decided.len(), 2, "{decided:?}");
    assert_eq!(decided[1]["reason"], "checks_changed", "{decided:?}");
    // The update moves the branch; CI passes there, the new head is told ready by this process,
    // and that record counts.
    w.until("the branch updated", |w| w.origin_head() != first);
    let new = w.origin_head();
    std::thread::sleep(TEN_INTERVALS);
    assert!(!w.asked(), "asked while the new head's CI is pending");
    w.pass_ci(&new);
    w.until("the new head told ready", |w| {
        w.readiness_of(&new).iter().any(|p| p["verdict"] == "ready")
    });
    w.until("the new head asked for", World::asked);
    let heads = w.requested_heads();
    assert!(
        heads.iter().all(|h| h.eq_ignore_ascii_case(&new)),
        "makibad's requests name only the new head {new}: {heads:?}"
    );
    w.stop();
}

/// A head told ready by the process before and no landing while makibad was down: the restarted
/// makibad does not ask while its PR watch has not read the head; once its first reading covers
/// the record (no new judgement), the head is asked for.
#[test]
fn a_stale_ready_record_is_asked_for_once_a_reading_covered_it() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("rb", 5);
    let first = w.ready_then_down("b.txt");
    w.restart(&first, |_| {});
    assert!(
        !w.asked(),
        "makibad asked for the merge of {first} before its PR watch read the head"
    );
    w.release_state();
    w.until("the head asked for", World::asked);
    let decided = w.readiness_of(&first);
    assert_eq!(decided.len(), 1, "no new judgement: {decided:?}");
    let heads = w.requested_heads();
    assert!(
        heads.iter().all(|h| h.eq_ignore_ascii_case(&first)),
        "{heads:?}"
    );
    w.stop();
}
