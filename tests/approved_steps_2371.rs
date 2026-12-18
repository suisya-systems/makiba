//! Issue 2371: before rerunning the failed jobs for the person's acceptance approval, makibad
//! checks that a failed `pull_request` run was started by the pull request the approval was posted
//! on. A rerun keeps the run's event, so a run another pull request of the same head started reads
//! that pull request's comments and cannot read the approval.
//!
//! makibad reads which pull request a run's event named from the run's `acceptance` job log, in
//! the time window of the step "Read the owner's approval comments": the line `  PR: <n>` of that
//! step's env header. A run of another pull request, or one makibad cannot place, is not rerun; the
//! step's record lists it as skipped, and when no run of the approval's own pull request was rerun
//! the secretary is told what the head needs. Runs of other events are rerun as before.
//!
//! The pass is driven through the library (`ApprovedSteps::pass`, `settle`) over a `state.db` the
//! test writes, with a stand-in `gh` made through tests/common/exe.rs; nothing reaches GitHub.

mod common;

use makiba::daemon::approved_steps::ApprovedSteps;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Once, OnceLock};
use std::time::Duration;

const H: &str = "3333333333333333333333333333333333333333";

/// The stand-in for `gh`. Its folder is named by the repository in the endpoint
/// (`repos/o/<name>/...`). Every call is logged in `calls`, one line each. A read of the comments
/// prints `comments`; of the runs, `runs`; of run <id>'s jobs, `jobs.<id>` (as the jq filter
/// gives them); of job <id>'s log, `log.<id>`. A rerun succeeds.
const STAND_IN: &str = r#"#!/bin/sh
ep=""; log=""
for a in "$@"; do
  case "$a" in repos/*) ep=$a ;; esac
  log="$log $a"
done
r=${ep#repos/}; r=${r#*/}; name=${r%%/*}
dir="$FAKE_GH_DIR/$name"
echo "$log" >> "$dir/calls"
case "$ep" in
  */issues/*/comments)
    cat "$dir/comments" 2>/dev/null; exit 0 ;;
  */rerun-failed-jobs)
    exit 0 ;;
  */actions/runs/*/jobs*)
    id=${ep%%/jobs*}; id=${id##*/}
    cat "$dir/jobs.$id" 2>/dev/null; exit 0 ;;
  */actions/jobs/*/logs)
    id=${ep%/logs}; id=${id##*/}
    cat "$dir/log.$id" 2>/dev/null; exit 0 ;;
  */actions/runs*)
    cat "$dir/runs" 2>/dev/null; exit 0 ;;
esac
echo "unexpected call" >> "$dir/calls"; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// The step whose env names the pull request whose comments the run reads.
const APPROVAL_STEP: &str = "Read the owner's approval comments";

/// PR 7 of task `t1` at head `H`, with the person's approval of it (pending entry 41, by
/// `merge`), and the approval comment already on the pull request.
struct Case {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    gh: PathBuf,
    approval: i64,
}

impl Case {
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let gh = home.join(name);
        assert!(!gh.exists(), "the case name {name} is used twice");
        std::fs::create_dir_all(&gh).unwrap();
        let repo = format!("o/{name}");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        prwatch::register(&w, "pr_opened", "t1", &repo, 7, H).unwrap();
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed', conclusion = 'failed'",
                [],
            )
            .unwrap();
        let comment = format!(
            "makiba acceptance approval\nrepository: {repo}\npull request: 7\nhead: {H}\n---\n-----BEGIN SSH SIGNATURE-----\nU1NIU0lH\n-----END SSH SIGNATURE-----\n"
        );
        let approval = w
            .append_event(&NewEvent {
                kind: "acceptance_approved",
                actor: Some("door"),
                payload: Some(&json!({
                    "repo": repo, "github_repo": repo, "pr": 7, "head": H,
                    "method": "merge", "failures": "x", "set": ["changed tests/answer.rs"],
                    "warnings": [], "pending_id": 41, "comment": comment, "gate_event": 1,
                    "task_id": "t1"})),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
        let c = Case {
            _tmp: tmp,
            db,
            gh,
            approval,
        };
        c.file(
            "comments",
            &format!("{}\n", serde_json::to_string(&comment).unwrap()),
        );
        c
    }

    fn w(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.gh.join(name), text).unwrap();
    }

    /// The failed workflow runs of the head: `(id, event)`.
    fn runs(&self, runs: &[(i64, &str)]) {
        let text: String = runs
            .iter()
            .map(|(id, event)| {
                format!(
                    "{}\n",
                    json!({"id": id, "run_attempt": 1, "status": "completed",
                           "conclusion": "failure", "event": event})
                )
            })
            .collect();
        self.file("runs", &text);
    }

    /// Run `run`'s `acceptance` job (id `run * 10`) and its log: `other` lines in the env of an
    /// earlier step, `own` lines in the env of the approval step.
    fn acceptance(&self, run: i64, other: &[&str], own: &[&str]) {
        let job = run * 10;
        self.file(
            &format!("jobs.{run}"),
            &format!(
                "{}\n",
                json!({"id": job, "steps": [
                    {"name": "Set up job", "started_at": "2026-12-18T04:00:00Z",
                     "completed_at": "2026-12-18T04:00:02Z"},
                    {"name": APPROVAL_STEP, "started_at": "2026-12-18T04:00:03Z",
                     "completed_at": "2026-12-18T04:00:05Z"},
                    {"name": "Run the acceptance check", "started_at": "2026-12-18T04:00:06Z",
                     "completed_at": "2026-12-18T04:00:09Z"}]})
            ),
        );
        let mut log = String::new();
        log.push_str("2026-12-18T04:00:00.1000000Z ##[group]Run something\n");
        log.push_str("2026-12-18T04:00:00.1100000Z env:\n");
        for l in other {
            log.push_str(&format!("2026-12-18T04:00:00.1200000Z {l}\n"));
        }
        log.push_str("2026-12-18T04:00:00.1300000Z ##[endgroup]\n");
        log.push_str("2026-12-18T04:00:03.1000000Z ##[group]Run dir=\"$RUNNER_TEMP/approvals\"\n");
        log.push_str("2026-12-18T04:00:03.1100000Z env:\n");
        log.push_str("2026-12-18T04:00:03.1200000Z   GH_TOKEN: ***\n");
        for l in own {
            log.push_str(&format!("2026-12-18T04:00:03.1300000Z {l}\n"));
        }
        log.push_str("2026-12-18T04:00:03.1400000Z ##[endgroup]\n");
        log.push_str("2026-12-18T04:00:05.2000000Z approval comments: 0\n");
        log.push_str("2026-12-18T04:00:08.0000000Z ACCEPTANCE: fail\n");
        self.file(&format!("log.{job}"), &log);
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.gh.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn reruns(&self, run: i64) -> usize {
        let needle = format!("actions/runs/{run}/rerun-failed-jobs");
        self.calls().iter().filter(|c| c.contains(&needle)).count()
    }

    /// The `acceptance_step` payloads of the approval whose step is `step`, in order.
    fn step(&self, step: &str) -> Vec<Value> {
        let w = self.w();
        let mut q = w
            .conn()
            .prepare("SELECT payload_json FROM events WHERE kind = 'acceptance_step' ORDER BY id")
            .unwrap();
        let rows: Vec<String> = q
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.iter()
            .map(|p| serde_json::from_str::<Value>(p).unwrap())
            .filter(|p| p["approval"] == json!(self.approval) && p["step"] == json!(step))
            .collect()
    }

    fn count(&self, kind: &str) -> i64 {
        self.w()
            .conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn notices(&self) -> Vec<String> {
        let w = self.w();
        let mut q = w
            .conn()
            .prepare(
                "SELECT body FROM messages WHERE recipient = ?1 AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        q.query_map([makiba::spec::AGENT_SECRETARY], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Passes until the step's `rerun` record is written (at most 60), then 5 more passes that
    /// must make no call.
    fn drive_to_end(&self) {
        let mut s = ApprovedSteps::new().again(Duration::ZERO);
        let w = self.w();
        for _ in 0..60 {
            if !self.step("rerun").is_empty() {
                break;
            }
            s.pass(&w).unwrap();
            s.settle();
        }
        assert_eq!(self.step("rerun").len(), 1, "calls: {:?}", self.calls());
        assert!(
            !self.calls().iter().any(|l| l.contains("unexpected call")),
            "{:?}",
            self.calls()
        );
        let before = self.calls().len();
        for _ in 0..5 {
            s.pass(&w).unwrap();
            s.settle();
        }
        assert_eq!(self.calls().len(), before, "{:?}", self.calls());
    }
}

/// The one notice of a case where no run of #7's own event was rerun.
fn assert_told(c: &Case, run: i64, what: &str) {
    let notices = c.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let n = &notices[0];
    for want in [
        &format!("run {run}") as &str,
        what,
        "pending entry 41",
        "#7",
        "#7's own pull_request event",
        "tell the person",
        "method merge",
    ] {
        assert!(n.contains(want), "{want:?} not in {n:?}");
    }
}

#[test]
fn a_run_another_pull_request_started_is_not_rerun_and_the_secretary_is_told() {
    let c = Case::new("other");
    c.runs(&[(21, "pull_request")]);
    c.acceptance(21, &[], &["  PR: 2359"]);
    c.drive_to_end();
    assert_eq!(c.reruns(21), 0, "{:?}", c.calls());
    let done = &c.step("rerun")[0];
    assert_eq!(done["outcome"], json!("other_pr"), "{done}");
    assert_eq!(done["skipped"], json!([{"run": 21, "pr": 2359}]), "{done}");
    assert_eq!(c.count("ci_rerun"), 0);
    assert_told(&c, 21, "#2359");
}

#[test]
fn a_run_of_the_approvals_own_pull_request_is_rerun() {
    let c = Case::new("own");
    c.runs(&[(21, "pull_request")]);
    c.acceptance(21, &[], &["  PR: 7"]);
    c.drive_to_end();
    assert_eq!(c.reruns(21), 1, "{:?}", c.calls());
    let done = &c.step("rerun")[0];
    assert_eq!(done["runs"], json!([21]), "{done}");
    assert_eq!(done["watch"], json!("taken_up"), "{done}");
    assert!(c.notices().is_empty(), "{:?}", c.notices());
}

#[test]
fn a_run_whose_pull_request_cannot_be_told_is_not_rerun() {
    let c = Case::new("untold");
    c.runs(&[(21, "pull_request")]);
    c.acceptance(21, &[], &[]);
    c.drive_to_end();
    assert_eq!(c.reruns(21), 0, "{:?}", c.calls());
    let done = &c.step("rerun")[0];
    assert_eq!(done["outcome"], json!("other_pr"), "{done}");
    assert_eq!(done["skipped"], json!([{"run": 21, "pr": null}]), "{done}");
    assert_told(&c, 21, "could not tell");
}

#[test]
fn only_the_approval_steps_env_names_the_pull_request() {
    let c = Case::new("otherstep");
    c.runs(&[(21, "pull_request")]);
    c.acceptance(21, &["  PR: 7"], &["  PR: 2359"]);
    c.drive_to_end();
    assert_eq!(c.reruns(21), 0, "{:?}", c.calls());
    let done = &c.step("rerun")[0];
    assert_eq!(done["outcome"], json!("other_pr"), "{done}");
    assert_eq!(done["skipped"], json!([{"run": 21, "pr": 2359}]), "{done}");
    assert_told(&c, 21, "#2359");
}

#[test]
fn two_numbers_in_the_approval_step_cannot_be_told() {
    let c = Case::new("two");
    c.runs(&[(21, "pull_request")]);
    c.acceptance(21, &[], &["  PR: 7", "  PR: 2359"]);
    c.drive_to_end();
    assert_eq!(c.reruns(21), 0, "{:?}", c.calls());
    let done = &c.step("rerun")[0];
    assert_eq!(done["skipped"], json!([{"run": 21, "pr": null}]), "{done}");
    assert_told(&c, 21, "could not tell");
}

#[test]
fn of_two_runs_only_the_approvals_own_is_rerun() {
    let c = Case::new("mixed");
    c.runs(&[(21, "pull_request"), (22, "pull_request")]);
    c.acceptance(21, &[], &["  PR: 7"]);
    c.acceptance(22, &[], &["  PR: 2359"]);
    c.drive_to_end();
    assert_eq!(c.reruns(21), 1, "{:?}", c.calls());
    assert_eq!(c.reruns(22), 0, "{:?}", c.calls());
    let done = &c.step("rerun")[0];
    assert_eq!(done["runs"], json!([21]), "{done}");
    assert_eq!(done["watch"], json!("taken_up"), "{done}");
    assert_eq!(done["skipped"], json!([{"run": 22, "pr": 2359}]), "{done}");
    assert!(c.notices().is_empty(), "{:?}", c.notices());
}

#[test]
fn a_push_run_is_rerun_and_the_secretary_is_still_told() {
    let c = Case::new("push");
    c.runs(&[(23, "push"), (22, "pull_request")]);
    c.acceptance(22, &[], &["  PR: 2359"]);
    c.drive_to_end();
    assert_eq!(c.reruns(23), 1, "{:?}", c.calls());
    assert_eq!(c.reruns(22), 0, "{:?}", c.calls());
    let done = &c.step("rerun")[0];
    assert_eq!(done["runs"], json!([23]), "{done}");
    assert_eq!(done["watch"], json!("taken_up"), "{done}");
    assert_ne!(done["outcome"], json!("other_pr"), "{done}");
    assert_eq!(done["skipped"], json!([{"run": 22, "pr": 2359}]), "{done}");
    assert_told(&c, 22, "#2359");
}
