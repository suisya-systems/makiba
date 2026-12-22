//! Issue 2657: when the merge gate refuses a head because a workflow run or a check there has not
//! finished, the person is asked nothing. makibad reads the head's runs and asks the gate again
//! itself once they have finished; the question comes only if a refusal still stands then, or if
//! one is still open an hour after the wait began, so that a run that never finishes is seen.
//!
//! The harness is `tests/gate_never_reviewed_head_2511.rs`'s, trimmed (that file keeps its own),
//! with the CI answers of `tests/gate_acceptance_approval.rs`: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder, and `gh` is a
//! stand-in script (`MAKIBA_GH`). The door is called in process; no makibad loop runs, the test
//! calls `AutoMerge::pass` itself. The hour is not waited for: the recorded times are set back. A
//! pass reads a head's runs at most once a minute, so each step takes a new `AutoMerge`, as after a
//! restart of makibad. Every case runs under `merge_approval_mode` `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

/// The stand-in for `gh`. The case's folder is named by the repository in the arguments. `pr view
/// <n>` prints `view.<n>`, a job's log `log.<id>`, and each read of a commit `<sha>.<kind>`: the
/// lines `--jq` prints.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""; ep=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) ep=$a; r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev="$a"
done
d="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$d/view.$3"; exit 0; fi
case "$ep" in
  */actions/jobs/*/logs) id=${ep#*/actions/jobs/}; cat "$d/log.${id%%/*}"; exit 0 ;;
  *check-runs?filter=all*) kind=checks ;;
  *check-runs*) kind=surface ;;
  */status*) kind=status ;;
  *event=pull_request*) kind=runs ;;
  */actions/runs*) kind=going ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
case "$ep" in
  */commits/*) sha=${ep#*/commits/}; sha=${sha%%/*} ;;
  *) sha=${ep#*head_sha=}; sha=${sha%%&*} ;;
esac
if [ -e "$d/$sha.$kind" ]; then cat "$d/$sha.$kind"; fi
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder and the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var(gate::READ_WAIT_ENV, "0");
            std::env::remove_var(auto_merge::AFTER_ENV);
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One project's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    base: String,
    /// The pull requests' head: it edits the test its test commit declares.
    head: String,
}

impl Case {
    /// PR 7 of the range task `t1`, in review, whose diff review passed. Its CI is recorded as
    /// failed in `acceptance` alone with an approvable log, and GitHub shows one workflow run
    /// still open.
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        let git = |args: &[&str]| git_in(&origin, args);
        let commit = |msg: &str, files: &[(&str, &str)]| {
            for (path, content) in files {
                let dest = origin.join(path);
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, content).unwrap();
            }
            git(&["add", "--all"]);
            git(&["commit", "-q", "-m", msg]);
            git(&["rev-parse", "HEAD"])
        };
        git(&["init", "-q", "-b", "main"]);
        let base = commit(
            "base",
            &[
                ("src/lib.rs", "pub fn answer() -> u32 { 41 }\n"),
                (".github/acceptance-check", "acceptance\n"),
                (".github/workflows/ci.yml", "on: pull_request\n"),
                ("scripts/acceptance-check.sh", "#!/bin/sh\necho base\n"),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", origin.display()),
                &url,
            ],
        );
        git(&["checkout", "-q", "-b", "feature"]);
        commit(
            "test\n\nAcceptance-Test: tests/answer.rs",
            &[("tests/answer.rs", "#[test]\nfn a() {}\n")],
        );
        let head = commit(
            "the change, and an edit of the declared test",
            &[
                ("src/lib.rs", "pub fn answer() -> u32 { 42 }\n"),
                ("tests/answer.rs", "#[test]\nfn a() { assert!(true) }\n"),
            ],
        );
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        std::fs::write(
            gh.join("log.501"),
            "2026-11-05T01:00:00.0000000Z acceptance-check: approvable changed tests/answer.rs\n",
        )
        .unwrap();

        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [name],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            base,
            head,
        };
        c.checks(&[("acceptance", "failure", 501), ("tests", "success", 502)]);
        c.a_run_is_open(true);
        c.pull_request("t1", 7);
        c
    }

    /// `task`, a code task of the range in review, has PR `pr` at the head, read by a passed diff
    /// round; its CI failed there in `acceptance` alone, approvable.
    fn pull_request(&self, task: &str, pr: i64) {
        git_in(
            &self.origin,
            &["update-ref", &format!("refs/pull/{pr}/head"), &self.head],
        );
        let view = json!({"number": pr, "url": format!("https://github.com/{}/pull/{pr}", self.repo),
                          "baseRefName": "main", "headRefOid": self.head,
                          "headRefName": format!("makiba/{task}")});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        StateWriter::open(&self.db)
            .unwrap()
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: &self.name,
                title: Some("T"),
                status: Some("review"),
                ..Default::default()
            })
            .unwrap();
        let c = self.conn();
        c.execute(
            "UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = ?1",
            [task],
        )
        .unwrap();
        c.execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             SELECT id, ?1 || '-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
               FROM runs WHERE task_id = ?1",
            [task],
        )
        .unwrap();
        c.execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
             SELECT ?1, ?2, ?3, id, 'completed', 'failed', strftime('%Y-%m-%dT%H:%M:%fZ','now')
               FROM runs WHERE task_id = ?4",
            rusqlite::params![self.repo, pr, self.head, task],
        )
        .unwrap();
        let review = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": self.head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        c.execute(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            [
                makiba::spec::worker_agent_id(task),
                json!({"result": review}).to_string(),
            ],
        )
        .unwrap();
        self.ci_recorded(task, pr, "failed");
        self.append(
            task,
            "acceptance_approvable",
            json!({"repo": self.repo, "pr": pr, "head_oid": self.head}),
        );
    }

    fn ci_recorded(&self, task: &str, pr: i64, status: &str) {
        self.append(
            task,
            "ci_completed",
            json!({"repo": self.repo, "pr": pr, "head_oid": self.head, "status": status,
                   "fail_count": i32::from(status == "failed"), "pending_count": 0,
                   "total_checks": 2, "probe_attempts": 1}),
        );
    }

    fn answer(&self, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{}.{kind}", self.head)), text).unwrap();
    }

    /// GitHub's checks at the head, each `(name, conclusion, id)`; a conclusion `""` is a check
    /// still at work.
    fn checks(&self, runs: &[(&str, &str, i64)]) {
        let surface: Vec<Value> = runs
            .iter()
            .map(|(name, c, id)| match *c {
                "" => json!({"name": name, "status": "in_progress", "conclusion": null, "id": id,
                             "app": "github-actions"}),
                c => json!({"name": name, "status": "completed", "conclusion": c, "id": id,
                            "app": "github-actions"}),
            })
            .collect();
        self.answer("surface", &surface);
        let done: Vec<Value> = runs
            .iter()
            .filter(|(_, c, _)| !c.is_empty())
            .map(|(name, c, id)| {
                json!({"app": ACTIONS, "name": name, "conclusion": c, "completed_at": T1,
                       "suite": 1, "id": id})
            })
            .collect();
        self.answer("checks", &done);
        self.answer(
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
    }

    /// Whether GitHub shows one of the head's two workflow runs as still open.
    fn a_run_is_open(&self, open: bool) {
        let second = if open { "in_progress" } else { "completed" };
        self.answer(
            "going",
            &[json!({"status": "completed"}), json!({"status": second})],
        );
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// An event of `task` written as makibad writes it, outside the door.
    fn append(&self, task: &str, kind: &str, payload: Value) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap()
    }

    /// Every event of `kind` recorded so far was recorded two hours ago.
    fn two_hours_ago(&self, kind: &str) {
        let n = self
            .conn()
            .execute(
                "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours')
                 WHERE kind = ?1",
                [kind],
            )
            .unwrap();
        assert!(n > 0, "no {kind} to set back");
    }

    /// A rerun's watch is at work on the head of `t1`.
    fn a_watch_is_at_work(&self) {
        let n = self
            .conn()
            .execute(
                "UPDATE pr_watches SET status = 'watching', conclusion = NULL, finished_at = NULL",
                [],
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    /// The payloads of every event of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// The idem of every merge request of makibad's, oldest first.
    fn requests(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT idem FROM commands WHERE verb = 'merge' AND actor = 'makibad' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Run the passes of a makibad started now until it has made `n` requests in all, none is in
    /// flight and each is recorded; then assert that it made no more than `n`.
    fn settle(&self, n: usize, when: &str) {
        let mut m = AutoMerge::new(Arc::clone(&self.door), Duration::ZERO);
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        // A hang watchdog only: the pass reports the request's end itself.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            let mine = self.requests();
            if m.in_flight() == 0
                && mine.len() >= n
                && self.events("merge_auto_requested").len() == mine.len()
            {
                assert_eq!(mine.len(), n, "{when}: {mine:?}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{when}: not done within 30 s: {mine:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The secretary's own merge request of PR 7 at the head; its answer.
    fn secretary_asks(&self) -> Value {
        self.door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head,
                       "method": "squash"}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// `(kind, status, question)` of every pending entry, oldest first.
    fn entries(&self) -> Vec<(String, String, String)> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT kind, status, question FROM pending ORDER BY id")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The person is asked one thing, the gate's question, and its words hold `words`.
    fn one_question(&self, words: &str) {
        let entries = self.entries();
        assert_eq!(entries.len(), 1, "{entries:?}");
        let (kind, status, question) = &entries[0];
        assert_eq!((kind.as_str(), status.as_str()), ("question", "escalated"));
        assert!(question.contains("Should it land as it is?"), "{question}");
        assert!(question.contains(words), "{question}");
        assert!(!question.contains("nobody is asked"), "{question}");
    }

    fn range_status(&self) -> String {
        self.conn()
            .query_row("SELECT status FROM ranges", [], |r| r.get(0))
            .unwrap()
    }

    /// makibad's first request was refused for the unfinished run or check, and nobody is asked.
    fn refused_and_nobody_asked(&self) {
        self.settle(1, "the first request");
        let gate = self.events("acceptance_gate");
        let last = gate.last().expect("the gate judged the head");
        assert_eq!(last["allow"], json!(false), "{last}");
        let reason = last["reason"].as_str().unwrap();
        assert!(reason.contains("has not finished"), "{reason}");
        assert_eq!(self.entries(), [], "asked while CI still runs");
        assert_eq!(self.range_status(), "active");
    }
}

#[test]
fn no_question_until_the_run_finishes_and_one_after_it_if_the_failure_stands() {
    let c = Case::new("open1");
    // One failed run and one unfinished run.
    c.checks(&[("acceptance", "failure", 501), ("tests", "failure", 502)]);
    c.refused_and_nobody_asked();
    // The secretary has nothing to do meanwhile.
    let said: String = c
        .conn()
        .query_row(
            "SELECT group_concat(body, ' ') FROM messages WHERE recipient = 'secretary'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(said.contains("asks again"), "{said}");

    // Nothing is asked of the gate or the person while the run is open.
    c.settle(1, "while the run is open");
    assert_eq!(c.events("acceptance_gate").len(), 1);
    assert_eq!(c.entries(), []);

    c.a_run_is_open(false);
    c.settle(2, "after the run finished");
    c.one_question("another check than the acceptance check failed");
    c.settle(2, "after the question");
}

#[test]
fn a_head_that_is_approvable_once_the_run_finished_gets_its_merge_entry_and_no_question() {
    let c = Case::new("open2");
    c.refused_and_nobody_asked();
    c.a_run_is_open(false);
    c.settle(2, "after the run finished");
    let entries = c.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(
        (entries[0].0.as_str(), entries[0].1.as_str()),
        ("merge", "open")
    );
}

#[test]
fn an_unfinished_check_beside_another_failed_one_asks_nobody_either() {
    let c = Case::new("open3");
    c.a_run_is_open(false);
    // The failed check comes first in GitHub's list.
    c.checks(&[
        ("tests", "failure", 502),
        ("acceptance", "failure", 501),
        ("slow", "", 503),
    ]);
    c.refused_and_nobody_asked();
    c.settle(1, "while the check is open");
    assert_eq!(c.entries(), []);
}

#[test]
fn a_run_that_never_finishes_is_asked_about_after_an_hour() {
    let c = Case::new("open4");
    c.refused_and_nobody_asked();
    c.two_hours_ago("ci_completed");
    c.settle(1, "the wait began just now");
    assert_eq!(c.entries(), []);

    c.two_hours_ago("acceptance_gate");
    c.settle(2, "after the hour");
    c.one_question("a workflow run at head");
    c.settle(2, "after the question");

    // Asked again with the run still open: the question stands, and no new hour begins.
    let v = c.secretary_asks();
    assert_eq!(v["status"], json!("refused"), "{v}");
    c.one_question("a workflow run at head");
    c.settle(2, "after the secretary's request");
    c.one_question("a workflow run at head");
}

#[test]
fn a_rerun_whose_watch_never_ends_is_asked_about_after_an_hour_too() {
    let c = Case::new("open5");
    c.refused_and_nobody_asked();
    c.a_watch_is_at_work();
    c.settle(1, "while the watch is at work");
    c.two_hours_ago("ci_completed");
    c.two_hours_ago("acceptance_gate");

    // Everything finished: the watch's own result comes next.
    c.a_run_is_open(false);
    c.settle(1, "the watch is about to end");
    assert_eq!(c.entries(), []);

    c.a_run_is_open(true);
    c.settle(2, "after the hour");
    c.one_question("a workflow run at head");
}

#[test]
fn a_second_wait_at_the_same_head_has_its_own_hour() {
    let c = Case::new("open6");
    c.checks(&[("acceptance", "failure", 501), ("tests", "failure", 502)]);
    c.refused_and_nobody_asked();
    c.a_run_is_open(false);
    c.settle(2, "after the run finished");
    c.one_question("another check than the acceptance check failed");
    c.two_hours_ago("ci_completed");
    c.two_hours_ago("acceptance_gate");

    // A run is open again: what the question asked about is no longer known.
    c.a_run_is_open(true);
    let v = c.secretary_asks();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let status: Vec<String> = c.entries().into_iter().map(|e| e.1).collect();
    assert_eq!(status, ["withdrawn"]);
    c.settle(2, "within the second hour");
    let status: Vec<String> = c.entries().into_iter().map(|e| e.1).collect();
    assert_eq!(status, ["withdrawn"]);
}

#[test]
fn a_newer_ci_result_during_the_wait_starts_the_hour_again_and_it_ends() {
    let c = Case::new("open7");
    c.refused_and_nobody_asked();
    c.two_hours_ago("ci_completed");
    c.two_hours_ago("acceptance_gate");
    // The run is still open, and no refusal follows the newer result.
    c.ci_recorded("t1", 7, "failed");
    c.settle(1, "within the hour of the newer result");
    assert_eq!(c.entries(), []);

    c.two_hours_ago("ci_completed");
    c.settle(2, "after that hour");
    c.one_question("a workflow run at head");
}

#[test]
fn a_head_whose_rerun_passed_meanwhile_is_asked_for_again() {
    let c = Case::new("open8");
    c.refused_and_nobody_asked();
    let refusal: i64 = c
        .conn()
        .query_row(
            "SELECT max(id) FROM events WHERE kind = 'acceptance_gate'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    c.checks(&[("acceptance", "success", 601), ("tests", "success", 602)]);
    c.a_run_is_open(false);
    c.ci_recorded("t1", 7, "passed");
    c.settle(1, "before the head is told ready");
    c.append(
        "t1",
        "queue_readiness",
        json!({"repo": c.repo, "pr": 7, "head_oid": c.head, "task_id": "t1",
               "base": "main", "base_tip": c.base, "ci_base": c.base,
               "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
               "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
    );
    c.settle(2, "after the head is told ready");
    let mine = c.requests();
    assert!(mine[1].ends_with(&format!("#ci-{refusal}")), "{mine:?}");
}

#[test]
fn refusals_that_wait_for_ci_do_not_pause_the_range() {
    let c = Case::new("open9");
    c.pull_request("t2", 8);
    c.settle(2, "both pull requests");
    let gate = c.events("acceptance_gate");
    assert_eq!(gate.len(), 2, "{gate:?}");
    assert_eq!(c.entries(), []);
    assert_eq!(c.range_status(), "active");

    // Each hour over: both are asked about, and the two refusals in a row pause the range.
    c.two_hours_ago("ci_completed");
    c.two_hours_ago("acceptance_gate");
    c.settle(4, "after the hour");
    assert_eq!(c.range_status(), "paused");
}
