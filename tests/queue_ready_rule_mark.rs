//! Issue 914 (docs/design/queue-ready.md): a `queue_readiness` record carries a mark of the rule
//! that wrote it (`rule`), and a `ready` record of the rule makibad runs now restores its
//! `base_tip` as the tip its watching reader covers, after a restart too. So, the base unmoved,
//! the restarted watching reader's first reading reads nothing (`Reading::Unchanged`): it never
//! takes the base the head holds (`git merge-base <head> <tip>`) nor reads the landings since.
//! A record of another rule still covers no tip, and its head is read whole (Issue 585).
//!
//! - A `ready` record written by makibad carries a numeric `rule`; after a restart, with main
//!   where the record judged it, the watching reader fetches the base again and again but runs no
//!   `merge-base` of the head, and no second decision is written.
//! - A `ready` record of the same head whose `rule` is one less (the rule before) is read whole
//!   after a restart: the watching reader runs `merge-base` of the head.
//!
//! The world is that of `tests/queue_ready_checker_landing.rs`, copied here: `makibad` runs in
//! this process on a state database of its own, per test, with one project whose repository sits
//! under a temporary repositories folder with a local bare `origin`, and one `review` code run
//! whose worktree is the run's own repository (`run_repo::create`) and whose branch is at origin.
//! Landings are commits pushed to origin's `main` from a clone of its own. `gh` is a stand-in
//! script (`MAKIBA_GH`): `gh pr view` answers `OPEN`, the head of the branch at origin and the
//! merge state of a file per pull request; every CI read answers passed and finished. No network.
//! In addition, `git` is a stand-in first on `PATH` that logs each call's arguments, one line, to
//! a file and runs the real git: what the readiness reader ran is read from that log. Each start
//! of makibad has a stop flag of its own and waits for a `base_resynced` of its own. The tests
//! run one at a time (one lock), since they share the process's environment.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo github.com/<o>/<r> --json ...: OPEN, the head of the branch at origin
# (the files origin and branch of pr-<n> in the repository's folder) and the merge state of the
# file status there. gh api --paginate repos/<o>/<r>/...: the CI reads of a head, all passed and
# finished. Every call is logged whole, one line, in the repository's folder (calls).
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
    if [ ! -e "$f/origin" ]; then echo "not found" >&2; exit 1; fi
    head=$(git --git-dir="$(cat "$f/origin")" rev-parse --verify "refs/heads/$(cat "$f/branch")") || exit 1
    printf '{"state":"OPEN","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"%s","isDraft":false}\n' "$head" "$(cat "$f/status")" ;;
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

/// The real git: the first `git` on `PATH` before the stand-in's folder is put first.
fn real_git() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH is set");
    std::env::split_paths(&path)
        .map(|d| d.join("git"))
        .find(|g| g.is_file())
        .expect("git on PATH")
}

/// The file the `git` stand-in logs each call to.
fn git_log() -> PathBuf {
    init().join("git-calls")
}

/// The folder the tests share (the stand-ins, their answers and logs, the repositories and
/// workers folders), with the environment set once before any test starts a thread.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers", "bin"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        let real = real_git();
        let log = root.join("git-calls");
        let git_stand_in = format!(
            "#!/bin/sh\n# Log the call's arguments, one line, then run the real git.\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            real.display()
        );
        common::exe::write(&root.join("bin").join("git"), git_stand_in);
        let path = std::env::var_os("PATH").unwrap();
        let mut dirs = vec![root.join("bin")];
        dirs.extend(std::env::split_paths(&path));
        let path = std::env::join_paths(dirs).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("PATH", path);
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

/// The lines of the `git` stand-in's log.
fn git_calls() -> Vec<String> {
    std::fs::read_to_string(git_log())
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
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
    task: String,
    branch: String,
    /// `o/<slug>`.
    name: String,
    pr: i64,
    /// The running makibad's stop flag and thread.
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
        StateWriter::open(&state.join("state.db")).unwrap();
        World {
            state,
            repo,
            origin,
            author,
            worktree,
            task,
            branch,
            name: format!("o/{slug}"),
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

    /// The run's worktree from the project's `main`, one commit writing `text` to `path`, its
    /// branch pushed to origin, the run `review` with its code launch, and the pull request
    /// recorded at that head with the stand-in reading `status`. The head.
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
        let answers = init()
            .join("answers")
            .join(self.name.replace('/', "_"))
            .join(format!("pr-{}", self.pr));
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(
            answers.join("origin"),
            self.origin.to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::fs::write(answers.join("branch"), &self.branch).unwrap();
        std::fs::write(answers.join("status"), status).unwrap();
        prwatch::register(&w, "pr_opened", &self.task, &self.name, self.pr, &head).unwrap();
        head
    }

    fn resyncs(&self) -> i64 {
        self.read()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
    }

    /// makibad started with a stop flag of its own, once its first Resync is handled (a
    /// `base_resynced` more than before), so the door's writes cannot race its start writes
    /// (Issue 181).
    fn start(&mut self) {
        assert!(self.daemon.is_none(), "makibad is already running");
        let before = self.resyncs();
        self.stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), self.stop.clone());
        self.daemon = Some(std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)
        }));
        let until = Instant::now() + WAIT;
        while self.resyncs() <= before {
            assert!(
                !self.daemon.as_ref().unwrap().is_finished(),
                "makibad ended before its first Resync"
            );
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

    /// The payloads of every `queue_readiness`, oldest first.
    fn readiness(&self) -> Vec<Value> {
        let c = self.read();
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

    /// Wait until `done` holds, or panic with what makibad wrote.
    fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        let until = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what} not seen after {WAIT:?}; queue_readiness: {:?}",
                self.readiness()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// makibad stopped and joined; its result must be Ok.
    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let ended = d.join().expect("makibad's thread panicked");
            assert!(ended.is_ok(), "makibad ended with {ended:?}");
        }
    }

    /// Lines of the git log that are the readiness reader's fetch of the base into its own ref.
    fn base_fetches(&self, calls: &[String]) -> usize {
        let into = format!(":refs/makiba/ready/{}/base", self.task);
        calls
            .iter()
            .filter(|l| l.contains(" fetch ") && l.contains(&into))
            .count()
    }

    /// Lines of the git log that are the readiness reader taking the base `head` holds
    /// (`git -C <repo> ... merge-base <head> <tip>`): a whole reading.
    fn whole_readings(&self, calls: &[String], head: &str) -> Vec<String> {
        let at = format!("-C {} ", self.repo.display());
        let mb = format!(" merge-base {head} ");
        calls
            .iter()
            .filter(|l| l.starts_with(&at) && l.contains(&mb))
            .cloned()
            .collect()
    }

    /// A head that changes no check, main moved by a docs landing, makibad started until the
    /// head is told ready, then stopped. The head and its `ready` payload.
    fn told_ready(&mut self) -> (String, Value) {
        let head = self.fork("src/lib.rs", "pub fn f() {}\n", "CLEAN");
        self.land("docs/note.md", "a note\n");
        self.start();
        self.until("a decision of the head", |w| {
            !w.readiness_of(&head).is_empty()
        });
        self.stop();
        let decided = self.readiness_of(&head);
        assert_eq!(decided.len(), 1, "one decision: {decided:?}");
        assert_eq!(decided[0]["verdict"], "ready", "{}", decided[0]);
        (head, decided[0].clone())
    }

    /// makibad started again; once its watching reader fetched the base twice more (its first
    /// reading has ended), the git calls made since this start.
    fn restart_until_watched(&mut self) -> Vec<String> {
        let from = git_calls().len();
        self.start();
        self.until("two fetches of the base by the restarted reader", |w| {
            w.base_fetches(&git_calls()[from..]) >= 2
        });
        git_calls()[from..].to_vec()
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

/// A `ready` record makibad writes carries the mark of its rule; after a restart, main unmoved,
/// the watching reader covers the record's tip and does not read the base whole.
#[test]
fn a_ready_record_of_this_rule_covers_its_tip_after_a_restart() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("ma", 7);
    let (head, ready) = w.told_ready();
    assert!(
        ready["rule"].is_i64(),
        "the ready record carries the mark of its rule: {ready}"
    );
    let main = git(&w.origin, &["rev-parse", "--verify", "refs/heads/main"]);
    assert_eq!(ready["base_tip"].as_str(), Some(main.as_str()), "{ready}");

    let calls = w.restart_until_watched();
    let decided = w.readiness_of(&head);
    w.stop();

    let whole = w.whole_readings(&calls, &head);
    assert!(
        whole.is_empty(),
        "the restarted reader read the base whole: {whole:#?}"
    );
    assert_eq!(decided.len(), 1, "one decision of the head: {decided:?}");
}

/// A `ready` record whose mark is of the rule before covers no tip: after a restart, main
/// unmoved, the watching reader reads the base whole.
#[test]
fn a_ready_record_of_another_rule_is_read_whole_after_a_restart() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("mb", 8);
    let (head, ready) = w.told_ready();
    let rule = ready["rule"].as_i64().unwrap_or(1);
    let mut before = ready.clone();
    before["rule"] = (rule - 1).into();
    {
        let sw = StateWriter::open(&w.state.join("state.db")).unwrap();
        sw.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&before),
            run_task_id: Some(&w.task),
            ..Default::default()
        })
        .unwrap();
    }

    let from = git_calls().len();
    w.start();
    w.until("a whole reading by the restarted reader", |w| {
        !w.whole_readings(&git_calls()[from..], &head).is_empty()
    });
    let decided = w.readiness_of(&head);
    w.stop();

    assert_eq!(
        decided.len(),
        2,
        "the two records of the head, no decision more: {decided:?}"
    );
}
