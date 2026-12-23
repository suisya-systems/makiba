//! Issue 2746: makibad reads a GitHub Actions job's log with a `gh` that refuses to print terminal
//! escape sequences unless told to, and with an older one that does not know that option.
//!
//! - Each place that reads such a log does so with both: the CI watch's two readings of the
//!   acceptance job, the notice of a failed CI, the merge gate's reading, and the reading of which
//!   pull request started a run before it is rerun for the person's approval.
//! - The option is given only to a `gh` that named it itself.
//! - A log that still cannot be read is a failed read for the gate, never an allowance.
//! - No escape sequence reaches a notice.
//!
//! Every log here holds colour codes. The stand-in `gh` answers from a folder named by the
//! repository, and its kind is the repository's name up to the first `-`; nothing reaches GitHub,
//! save `a_real_gh_reads_the_log_it_is_given` when a person names a job for it.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::approved_steps::ApprovedSteps;
use makiba::daemon::gate::{Ci, READ_WAIT_ENV};
use makiba::daemon::prwatch::{self, not_approvable_lines, only_approvable_acceptance};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const HEAD: &str = "4444444444444444444444444444444444444444";
const OPTION: &str = "--allow-escape-sequences";

/// The stand-in for `gh`. A job's log, by the kind of `gh`:
/// - `refuses`: printed only with the option; else the words gh 2.108.0 was seen to say, exit 1;
/// - `older`: printed; any call with the option is an unknown flag;
/// - `broken`: never printed, HTTP 502;
/// - `stuck`: refused without the option, HTTP 502 with it.
const STAND_IN: &str = r#"#!/bin/sh
ep=""; allowed=no
for a in "$@"; do
  case "$a" in
    repos/*) ep=$a ;;
    --allow-escape-sequences) allowed=yes ;;
  esac
done
r=${ep#repos/}; r=${r#*/}; name=${r%%/*}; kind=${name%%-*}
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
if [ "$allowed" = yes ] && [ "$kind" = older ]; then
  echo "unknown flag: --allow-escape-sequences" >&2; exit 1
fi
answer() { if [ -e "$dir/$1" ]; then cat "$dir/$1"; fi; exit 0; }
case "$ep" in
  */actions/jobs/*/logs)
    case "$kind$allowed" in
      refusesno|stuckno)
        echo "the response contains terminal escape sequences; pass --allow-escape-sequences to output it anyway" >&2
        exit 1 ;;
      broken*|stuckyes) echo "HTTP 502: Bad Gateway" >&2; exit 1 ;;
    esac
    id=${ep%/logs}; answer "log.${id##*/}" ;;
  */actions/jobs/*) answer "job.${ep##*/}" ;;
  */actions/runs/*/jobs*) id=${ep%%/jobs*}; answer "jobs.${id##*/}" ;;
  */rerun-failed-jobs) exit 0 ;;
  */actions/runs*) answer runs ;;
  */issues/*/comments) answer comments ;;
  */commits/*/check-runs*) answer check-runs ;;
  */commits/*/status*) answer status ;;
esac
echo "no such answer" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> &'static Path {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: set once, before this file's tests read the environment or start a thread.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var(READ_WAIT_ENV, "0");
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
        }
    });
    HOME.get().unwrap().path()
}

/// One repository `o/<kind>-<what>` of the stand-in.
struct Repo {
    name: String,
    dir: PathBuf,
}

impl Repo {
    fn new(kind: &str, what: &str) -> Repo {
        let name = format!("{kind}-{what}");
        let dir = init().join(&name);
        assert!(!dir.exists(), "the name {name} is used twice");
        std::fs::create_dir_all(&dir).unwrap();
        Repo { name, dir }
    }

    fn slug(&self) -> String {
        format!("o/{}", self.name)
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn log_calls(&self) -> Vec<String> {
        let mut all = self.calls();
        all.retain(|c| c.contains("/logs"));
        all
    }

    /// The option was given only to a `gh` that named it: never to one that did not.
    fn assert_option_only_where_offered(&self) {
        let given = self.calls().iter().filter(|c| c.contains(OPTION)).count();
        if self.name.starts_with("older") || self.name.starts_with("broken") {
            assert_eq!(given, 0, "{:?}", self.calls());
        } else {
            assert_eq!(given * 2, self.log_calls().len(), "{:?}", self.calls());
        }
    }
}

fn gh() -> String {
    init().join("gh").display().to_string()
}

fn line(sec: u32, text: &str) -> String {
    format!("2026-12-23T10:00:{sec:02}.0000000Z {text}\n")
}

const RED: &str = "\u{1b}[31m";
const OFF: &str = "\u{1b}[0m";

fn failed_job(name: &str, id: i64) -> Value {
    json!({"name": name, "status": "completed", "conclusion": "failure", "id": id,
           "app": "github-actions"})
}

/// A log whose every checker line is approvable, with colour codes beside them.
fn approvable_log() -> String {
    line(1, &format!("{RED}cargo test{OFF}"))
        + &line(2, "acceptance-check: approvable changed tests/a.rs")
        + &line(3, "ACCEPTANCE: fail")
}

fn with_both(what: &str, check: impl Fn(&Repo)) {
    for kind in ["refuses", "older"] {
        let repo = Repo::new(kind, what);
        check(&repo);
        repo.assert_option_only_where_offered();
    }
}

#[test]
fn the_watch_reads_an_approvable_acceptance_log() {
    with_both("approvable", |repo| {
        repo.file("log.11", &approvable_log());
        assert!(
            only_approvable_acceptance(
                &gh(),
                &repo.slug(),
                &[failed_job("acceptance", 11)],
                &AtomicBool::new(false)
            ),
            "{}: {:?}",
            repo.name,
            repo.calls()
        );
    });
}

#[test]
fn the_watch_reads_the_lines_that_are_not_approvable_without_escape_sequences() {
    with_both("lines", |repo| {
        repo.file(
            "log.12",
            &(line(1, &format!("{RED}cargo test{OFF}"))
                + &line(
                    2,
                    &format!("acceptance-check: {RED}tests/a.rs{OFF} fails at head\u{7}"),
                )
                + &line(3, "acceptance-check: not approvable")),
        );
        assert_eq!(
            not_approvable_lines(
                &gh(),
                &repo.slug(),
                &[failed_job("acceptance", 12)],
                &AtomicBool::new(false)
            ),
            Some(vec![
                "acceptance-check: tests/a.rs fails at head".to_string(),
                "acceptance-check: not approvable".to_string(),
            ]),
            "{}",
            repo.name
        );
    });
}

#[test]
fn the_gate_reads_the_logs_exact_bytes() {
    with_both("gate", |repo| {
        repo.file("log.13", &approvable_log());
        let mut ci = Ci::new(&gh());
        match ci.job_log(&repo.slug(), 13) {
            Ok(log) => assert_eq!(log, approvable_log(), "{}", repo.name),
            Err(e) => panic!("{}: {}", repo.name, e.0),
        }
        assert_eq!(ci.unavailable(), None);
    });
}

#[test]
fn a_log_that_still_cannot_be_read_is_a_failed_read_and_allows_nothing() {
    for kind in ["broken", "stuck"] {
        let repo = Repo::new(kind, "unread");
        // What the log would allow, were it read.
        repo.file("log.14", &approvable_log());
        let mut ci = Ci::new(&gh());
        assert!(ci.job_log(&repo.slug(), 14).is_err(), "{kind}");
        let why = ci.unavailable().unwrap_or_default().to_string();
        assert!(why.contains("HTTP 502: Bad Gateway"), "{kind}: {why:?}");
        assert!(
            !only_approvable_acceptance(
                &gh(),
                &repo.slug(),
                &[failed_job("acceptance", 14)],
                &AtomicBool::new(false)
            ),
            "{kind}"
        );
        repo.assert_option_only_where_offered();
    }
}

/// `state.db` in `dir` with run `t1` and pull request 7 of `repo` at `HEAD` watched.
fn watched(dir: &Path, repo: &Repo) -> StateWriter {
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    prwatch::register(&w, "pr_opened", "t1", &repo.slug(), 7, HEAD).unwrap();
    w
}

#[test]
fn a_run_is_rerun_for_the_approval_once_its_log_names_the_pull_request() {
    with_both("rerun", |repo| {
        let tmp = tempfile::tempdir().unwrap();
        let w = watched(tmp.path(), repo);
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed', conclusion = 'failed'",
                [],
            )
            .unwrap();
        let comment = "makiba acceptance approval\n";
        w.append_event(&NewEvent {
            kind: "acceptance_approved",
            actor: Some("door"),
            payload: Some(&json!({
                "repo": repo.slug(), "github_repo": repo.slug(), "pr": 7, "head": HEAD,
                "method": "merge", "failures": "x", "set": ["changed tests/a.rs"],
                "warnings": [], "pending_id": 41, "comment": comment, "gate_event": 1,
                "task_id": "t1"})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
        repo.file("comments", &format!("{}\n", json!(comment)));
        repo.file(
            "runs",
            &format!(
                "{}\n",
                json!({"id": 21, "run_attempt": 1, "status": "completed",
                       "conclusion": "failure", "event": "pull_request"})
            ),
        );
        repo.file(
            "jobs.21",
            &format!(
                "{}\n",
                json!({"id": 210, "steps": [{"name": "Read the owner's approval comments",
                    "started_at": "2026-12-23T10:00:03Z",
                    "completed_at": "2026-12-23T10:00:05Z"}]})
            ),
        );
        repo.file(
            "log.210",
            &(line(4, "##[group]Run gh api")
                + &line(4, &format!("{RED}gh api{OFF}"))
                + &line(4, "  PR: 7")
                + &line(4, "##[endgroup]")),
        );
        let rerun = || {
            let calls = repo.calls();
            calls
                .iter()
                .filter(|c| c.contains("runs/21/rerun-failed-jobs"))
                .count()
        };
        let mut steps = ApprovedSteps::new().again(Duration::ZERO);
        for _ in 0..60 {
            if rerun() > 0 {
                break;
            }
            steps.pass(&w).unwrap();
            steps.settle();
        }
        assert_eq!(rerun(), 1, "{}: {:?}", repo.name, repo.calls());
    });
}

/// The secretary's notice that the CI of `repo`'s pull request 7 failed, from a running makibad.
fn failed_notice(repo: &Repo) -> String {
    let failed = failed_job("test", 15);
    repo.file("check-runs", &format!("{failed}\n"));
    repo.file(
        "job.15",
        &format!(
            "{}\n",
            json!({"steps": [{"name": "Run tests", "number": 1, "conclusion": "failure",
                "started_at": "2026-12-23T10:00:01Z", "completed_at": "2026-12-23T10:00:05Z"}]})
        ),
    );
    repo.file(
        "log.15",
        &(line(2, &format!("{RED}thread 'adds' panicked at a.rs:1{OFF}"))
            + &line(3, "##[error]Process completed with exit code 101.")),
    );
    let tmp = tempfile::tempdir().unwrap();
    let w = watched(tmp.path(), repo);
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop) = (tmp.path().to_path_buf(), Arc::clone(&stop));
        std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
        })
    };
    let like = format!("CI failed for {}#7 %", repo.slug());
    // A hang watchdog: the notice is what is waited for.
    let until = Instant::now() + Duration::from_secs(60);
    let mut found = None;
    while found.is_none() && Instant::now() < until {
        found = w
            .conn()
            .query_row(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND body LIKE ?1",
                [&like],
                |r| r.get::<_, String>(0),
            )
            .ok();
        std::thread::sleep(Duration::from_millis(25));
    }
    stop.store(true, Ordering::SeqCst);
    let ended = daemon.join();
    found.unwrap_or_else(|| panic!("no notice; makibad: {ended:?}; gh: {:?}", repo.calls()))
}

#[test]
fn the_notice_of_a_failed_ci_holds_the_log_without_escape_sequences() {
    with_both("notice", |repo| {
        let body = failed_notice(repo);
        assert!(
            body.contains("thread 'adds' panicked at a.rs:1"),
            "{}: {body}",
            repo.name
        );
        assert!(!body.contains("could not be read"), "{body}");
        assert!(!body.contains('\u{1b}'), "{body:?}");
    });
}

/// For a try by hand, with the person's own `gh`:
/// `MAKIBA_TRY_JOB_LOG=<owner>/<name>:<job id> cargo test --locked --test gh_refuses_escapes_2746
/// a_real_gh -- --nocapture`. It tells the log's size, never its text. Without the variable, as in
/// CI, it tries nothing and shows nothing.
#[test]
fn a_real_gh_reads_the_log_it_is_given() {
    let Ok(job) = std::env::var("MAKIBA_TRY_JOB_LOG") else {
        println!("MAKIBA_TRY_JOB_LOG is not set: nothing was tried");
        return;
    };
    let (repo, id) = job.split_once(':').expect("<owner>/<name>:<job id>");
    let mut ci = Ci::new("gh");
    match ci.job_log(repo, id.parse().expect("a job id")) {
        Ok(log) => println!(
            "read {} bytes; holds an escape sequence: {}",
            log.len(),
            log.contains('\u{1b}')
        ),
        Err(e) => panic!("the log could not be read: {}", e.0),
    }
}
