//! Issue 2339: a GitHub Actions job that GitHub never started (no runner, no steps, and the
//! annotation "The job was not acquired by Runner of type hosted") is a runner capacity stall, not
//! a failure of the change. `makibad` reruns the head's failed jobs once, through the call the
//! acceptance approval's rerun makes, and tells nobody that CI failed; the same head failing the
//! same way again, or a rerun call that reports failure, goes to the secretary only.
//!
//! The daemon runs in this process on the stand-in base, `makiba pr` is the door's verb called
//! through `Door::handle`, and `gh` is a stand-in script (`MAKIBA_GH`) that answers from files of a
//! folder named by the repository and writes the kind of each call to `calls`. A POST of a rerun
//! switches the check runs and the workflow runs to their `.after` files, as GitHub's new attempt
//! does. Every wait is on a recorded event.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::{door::Door, door::issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STAND_IN: &str = r#"#!/bin/sh
# gh api [--paginate] [--method POST] <endpoint> [--jq <expr>]: the answer is the file of that call,
# if any; after a rerun was posted, the `.after` file of a head's checks and runs when there is one.
ep=""
for a in "$@"; do
  case "$a" in repos/*) ep="$a"; break ;; esac
done
case "$ep" in
  repos/*/actions/runs/*/rerun-failed-jobs) kind=post ;;
  repos/*/commits/*/check-runs*) kind=check-runs ;;
  repos/*/commits/*/status*) kind=status ;;
  repos/*/actions/runs*) kind=runs ;;
  repos/*/check-runs/*/annotations) kind=annotations ;;
  repos/*/actions/jobs/*/logs) kind=logs ;;
  repos/*/actions/jobs/*) kind=job ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
path=${ep#repos/}; owner=${path%%/*}; rest=${path#*/}; name=${rest%%/*}; rest=${rest#*/}
dir="$FAKE_GH_DIR/${owner}_${name}"
echo "$kind" >> "$dir/calls"
if [ -e "$dir/$kind.fail" ]; then echo "boom" >&2; exit 1; fi
case "$kind" in
  post) touch "$dir/posted"; exit 0 ;;
  job|logs) id=${ep#*/actions/jobs/}; id=${id%%/*}; file="$dir/$kind-$id" ;;
  annotations) id=${rest#check-runs/}; id=${id%%/*}; file="$dir/$kind-$id" ;;
  runs) oid=${ep#*head_sha=}; oid=${oid%%&*}; file="$dir/$oid.$kind" ;;
  *) oid=${rest#commits/}; oid=${oid%%/*}; file="$dir/$oid.$kind" ;;
esac
if [ -e "$dir/posted" ] && [ -e "$file.after" ]; then file="$file.after"; fi
if [ -e "$file" ]; then cat "$file"; fi
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder. The environment is set once, before any daemon of this process starts.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
            std::env::set_var("MAKIBA_PRWATCH_INFRA_WAIT_MS", "40");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NOT_ACQUIRED: &str =
    "The job was not acquired by Runner of type hosted even after multiple attempts\n";

/// One organization's folder with `state.db`, a run `t1` and the secretary's key.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    gh: PathBuf,
    repo: String,
}

impl Org {
    /// `repo` is `o/<name>`; the stand-in's folder for it is made empty.
    fn new(name: &str, run_status: &str) -> Org {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let gh = home.join(format!("o_{name}"));
        std::fs::create_dir_all(&gh).unwrap();
        let org = Org {
            _tmp: tmp,
            dir,
            door,
            key,
            gh,
            repo: format!("o/{name}"),
        };
        org.pr("opened");
        org.db()
            .execute(
                "UPDATE runs SET status = ?1 WHERE task_id = 't1'",
                [run_status],
            )
            .unwrap();
        if run_status == "parked" {
            org.db()
                .execute_batch(
                    "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
                     VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');
                     INSERT INTO pending (run_id, kind, question, status) VALUES (1, 'question', 'q', 'escalated')",
                )
                .unwrap();
        }
        org
    }

    fn pr(&self, state: &str) -> Value {
        self.door
            .handle(
                Some(&self.key),
                "pr",
                json!({"state": state, "repo": self.repo, "pr": 5, "head": A, "task": "t1"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pr {state}: {e:?}"))
    }

    fn file(&self, name: &str, text: &str) {
        let tmp = self.gh.join("answer.tmp");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(tmp, self.gh.join(name)).unwrap();
    }

    /// The lines `gh --jq` prints for the checks (`check-runs`) or the runs (`runs`) of the head;
    /// `after`: of the attempt a rerun starts.
    fn answer(&self, call: &str, after: bool, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let suffix = if after { ".after" } else { "" };
        self.file(&format!("{A}.{call}{suffix}"), &text);
    }

    /// Job `id` as the detection reads it, and the annotations of its check run.
    fn job(&self, id: i64, attempt: i64, runner: Value, steps: Value, annotation: &str) {
        self.file(
            &format!("job-{id}"),
            &format!(
                "{}\n",
                json!({"run_id": 9, "run_attempt": attempt, "runner_name": runner, "steps": steps})
            ),
        );
        self.file(&format!("annotations-{id}"), annotation);
    }

    /// A job GitHub never started: no runner, no steps, the capacity annotation.
    fn never_started(&self, id: i64, attempt: i64) {
        self.job(id, attempt, Value::Null, json!([]), NOT_ACQUIRED);
    }

    fn fail(&self, kind: &str) {
        std::fs::write(self.gh.join(format!("{kind}.fail")), "").unwrap();
    }

    fn calls(&self, kind: &str) -> usize {
        std::fs::read_to_string(self.gh.join("calls"))
            .map(|t| t.lines().filter(|l| *l == kind).count())
            .unwrap_or(0)
    }

    fn db(&self) -> Connection {
        let c = Connection::open(self.dir.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let db = self.db();
        let mut stmt = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        stmt.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn bodies(&self, recipient: &str, like: &str) -> Vec<String> {
        let db = self.db();
        let mut stmt = db
            .prepare("SELECT body FROM messages WHERE recipient = ?1 AND body LIKE ?2 ORDER BY id")
            .unwrap();
        stmt.query_map([recipient, like], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Every message to the worker of `t1`.
    fn worker(&self) -> Vec<String> {
        self.bodies("w-t1", "%")
    }

    fn start(&self) -> Daemon {
        let before = self.events("dispatcher_started").len();
        let d = Daemon::start(&self.dir);
        wait("makibad to start", || {
            self.events("dispatcher_started").len() > before
        });
        d
    }
}

/// `makibad` in this process, stopped when dropped.
struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Daemon {
    fn start(dir: &Path) -> Daemon {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, stop) = (dir.to_path_buf(), Arc::clone(&stop));
            std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
            })
        };
        Daemon {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

fn settle() {
    std::thread::sleep(Duration::from_millis(600));
}

fn green(name: &str) -> Value {
    json!({"name": name, "status": "completed", "conclusion": "success"})
}

fn actions(repo: &str, name: &str, id: i64, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": name, "status": status, "conclusion": conclusion,
           "app": "github-actions",
           "url": format!("https://github.com/{repo}/actions/runs/9/job/{id}")})
}

fn cancelled(repo: &str, id: i64) -> Value {
    actions(repo, "transfer-macos", id, "completed", json!("cancelled"))
}

fn runs(attempt: i64, status: &str) -> Value {
    json!({"id": 9, "run_attempt": attempt, "status": status})
}

/// The head's first attempt: `transfer-macos` (501) cancelled, never started, and a passed `fmt`.
fn first_attempt_never_started(org: &Org) {
    org.answer(
        "check-runs",
        false,
        &[cancelled(&org.repo, 501), green("fmt")],
    );
    org.answer("runs", false, &[runs(1, "completed")]);
    org.never_started(501, 1);
}

#[test]
fn a_job_github_never_started_is_rerun_once_and_nobody_is_told_ci_failed() {
    let org = Org::new("first", "review");
    first_attempt_never_started(&org);
    // The rerun's attempt is queued.
    org.answer(
        "check-runs",
        true,
        &[
            actions(&org.repo, "transfer-macos", 502, "queued", Value::Null),
            green("fmt"),
        ],
    );
    org.answer("runs", true, &[runs(2, "queued")]);
    let _d = org.start();
    wait("the rerun to be recorded", || {
        !org.events("ci_infra_rerun").is_empty()
    });
    settle();

    assert_eq!(org.calls("post"), 1);
    let infra = org.events("ci_infra_rerun");
    assert_eq!(infra.len(), 1, "{infra:?}");
    assert_eq!(infra[0]["head_oid"], A);
    assert_eq!(infra[0]["reason"], "runner_not_acquired");
    // The head is watched again as a rerun, whose attempt is the one makibad asked for.
    let rerun = org.events("ci_rerun");
    assert_eq!(rerun.len(), 1, "{rerun:?}");
    assert_eq!(rerun[0]["run_id"], 9);
    assert_eq!(rerun[0]["run_attempt"], 2);
    assert!(org.events("ci_completed").is_empty());
    assert!(org.events("ci_infra_stop").is_empty());
    assert_eq!(org.worker(), Vec::<String>::new());
    assert_eq!(
        org.bodies("secretary", "CI failed%"),
        Vec::<String>::new(),
        "nobody is told that CI failed"
    );
}

#[test]
fn the_same_head_never_started_again_goes_to_the_secretary_only() {
    let org = Org::new("second", "parked");
    first_attempt_never_started(&org);
    org.answer(
        "check-runs",
        true,
        &[cancelled(&org.repo, 503), green("fmt")],
    );
    org.answer("runs", true, &[runs(2, "completed")]);
    org.never_started(503, 2);
    let _d = org.start();
    wait("the stop to be recorded", || {
        !org.events("ci_infra_stop").is_empty()
    });
    settle();

    assert_eq!(org.calls("post"), 4, "the head is rerun up to the bound");
    assert_eq!(org.events("ci_infra_rerun").len(), 4);
    let stop = org.events("ci_infra_stop");
    assert_eq!(stop.len(), 1, "{stop:?}");
    assert_eq!(stop[0]["reason"], "runner_not_acquired_again");
    let done = org.events("ci_completed");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0]["status"], "failed");
    assert!(
        done[0]["run_attempts"].is_object(),
        "the result keeps the attempts it concluded on: {done:?}"
    );
    let notices = org.bodies("secretary", "GitHub did not start %");
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("transfer-macos"), "{notices:?}");
    assert!(notices[0].contains("told no worker"), "{notices:?}");
    // Issue 2383: the notice says how often the head was rerun and what the secretary can do.
    assert!(notices[0].contains("rerun 4 times"), "{notices:?}");
    assert!(notices[0].contains("by hand"), "{notices:?}");
    assert_eq!(org.bodies("secretary", "CI failed%"), Vec::<String>::new());
    assert_eq!(
        org.worker(),
        Vec::<String>::new(),
        "not even a parked worker is woken"
    );
}

/// Issue 2383: a head never started at attempt 1 and again at makibad's rerun is rerun a further
/// time, and the secretary is told nothing yet.
#[test]
fn a_head_never_started_at_two_attempts_gets_a_further_rerun() {
    let org = Org::new("further", "review");
    first_attempt_never_started(&org);
    org.answer(
        "check-runs",
        true,
        &[cancelled(&org.repo, 503), green("fmt")],
    );
    org.answer("runs", true, &[runs(2, "completed")]);
    org.never_started(503, 2);
    let _d = org.start();
    wait("the second rerun to be recorded", || {
        org.events("ci_infra_rerun").len() >= 2
    });

    assert!(org.calls("post") >= 2);
    assert!(org.events("ci_infra_stop").is_empty());
    assert_eq!(org.bodies("secretary", "GitHub did not start %").len(), 0);
    assert_eq!(org.worker(), Vec::<String>::new());
}

#[test]
fn a_rerun_call_that_reports_failure_goes_to_the_secretary_only() {
    let org = Org::new("postfails", "review");
    first_attempt_never_started(&org);
    org.fail("post");
    let _d = org.start();
    wait("the stop to be recorded", || {
        !org.events("ci_infra_stop").is_empty()
    });
    settle();

    assert_eq!(org.calls("post"), 1);
    let stop = org.events("ci_infra_stop");
    assert_eq!(stop.len(), 1, "{stop:?}");
    assert!(
        stop[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("rerun_failed"),
        "{stop:?}"
    );
    // The call may have been applied, so the head is not asked a second time.
    assert_eq!(org.events("ci_infra_rerun").len(), 1);
    assert_eq!(org.events("ci_completed").len(), 1);
    let notices = org.bodies("secretary", "GitHub did not start %");
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("reported failure"), "{notices:?}");
    assert_eq!(org.worker(), Vec::<String>::new());
}

/// A failure that is not "never started" stays a failure, with no rerun asked.
fn stays_a_failure(name: &str, setup: impl FnOnce(&Org)) {
    let org = Org::new(name, "review");
    first_attempt_never_started(&org);
    setup(&org);
    let _d = org.start();
    wait("the result", || !org.events("ci_completed").is_empty());
    settle();

    assert_eq!(org.calls("post"), 0, "{name}");
    assert!(org.events("ci_infra_rerun").is_empty(), "{name}");
    assert!(org.events("ci_infra_stop").is_empty(), "{name}");
    assert_eq!(org.bodies("secretary", "CI failed%").len(), 1, "{name}");
    assert_eq!(org.worker().len(), 1, "{name}");
}

#[test]
fn a_cancelled_job_that_ran_a_step_stays_a_failure() {
    stays_a_failure("ranstep", |org| {
        org.job(
            501,
            1,
            json!("GitHub Actions 7"),
            json!(["Set up job"]),
            NOT_ACQUIRED,
        );
    });
}

#[test]
fn a_real_failure_beside_a_never_started_job_stays_a_failure() {
    stays_a_failure("mixed", |org| {
        org.answer(
            "check-runs",
            false,
            &[
                cancelled(&org.repo, 501),
                actions(&org.repo, "test", 504, "completed", json!("failure")),
                green("fmt"),
            ],
        );
        org.job(504, 1, json!("GitHub Actions 8"), json!(["Test"]), "");
    });
}

#[test]
fn a_job_read_that_fails_stays_a_failure() {
    stays_a_failure("unreadable", |org| org.fail("job"));
}
