//! Issue 1948: when CI at a head fails with the `acceptance` job's log holding
//! `acceptance-check: not approvable`, makibad records the checker's lines with the result, names
//! them in the CI notice, and the refusal of a merge request at that head names them too.
//!
//! The daemon runs in this process on the stand-in base, and the door's `pr` and `merge` verbs are
//! called through `Door::handle` with the secretary's key (as in tests/ci_failed_log.rs). `gh` is
//! a stand-in script (`MAKIBA_GH`): it answers the check runs, the statuses, the workflow runs, a
//! job's steps, a job's log and, once its file is written, `pr view`, from files in a folder named
//! by the repository, and writes the kind of each call to `calls`. `MAKIBA_REPOS_DIR` is an empty
//! folder, so the gate, once it has read the pull request, refuses it as `rejected`.
//!
//! Both sides: a log with `not approvable` leaves the lines in the record, the notice and the
//! refusal; a log with approvable records only, and a later passed result at the same head, leave
//! none.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::delivery::wrap;
use makiba::daemon::prwatch::not_approvable_lines;
use makiba::daemon::{door::Door, door::issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{BODY_LIMIT, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo <r> ...: the file pr-view of that repository, if any.
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  repo=""; prev=""
  for a in "$@"; do
    [ "$prev" = "--repo" ] && repo="$a"
    prev="$a"
  done
  dir="$FAKE_GH_DIR/$(echo "$repo" | tr / _)"
  echo "pr-view" >> "$dir/calls"
  if [ -e "$dir/pr-view" ]; then cat "$dir/pr-view"; exit 0; fi
  echo "no pull request" >&2; exit 1
fi
# gh api [--paginate] <endpoint> [--jq <expr>]: the answer is the file of that call, if any.
ep=""
for a in "$@"; do
  case "$a" in repos/*) ep="$a"; break ;; esac
done
case "$ep" in
  repos/*/commits/*/check-runs*) kind=check-runs ;;
  repos/*/commits/*/status*) kind=status ;;
  repos/*/actions/runs*) kind=runs ;;
  repos/*/actions/jobs/*/logs) kind=logs ;;
  repos/*/actions/jobs/*) kind=job ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
path=${ep#repos/}; owner=${path%%/*}; rest=${path#*/}; name=${rest%%/*}; rest=${rest#*/}
dir="$FAKE_GH_DIR/${owner}_${name}"
echo "$kind" >> "$dir/calls"
case "$kind" in
  job|logs) id=${ep#*/actions/jobs/}; id=${id%%/*}; file="$dir/$kind-$id" ;;
  runs) oid=${ep#*head_sha=}; oid=${oid%%&*}; file="$dir/$oid.$kind" ;;
  *) oid=${rest#commits/}; oid=${oid%%/*}; file="$dir/$oid.$kind" ;;
esac
if [ -e "$file" ]; then cat "$file"; exit 0; fi
case "$kind" in logs|job) echo "not found" >&2; exit 1 ;; esac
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
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const STAMP: &str = "2026-11-23T10:00:30.0000000Z";
const NA: &str = "acceptance-check: not approvable";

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
    fn new(name: &str) -> Org {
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
        Org {
            _tmp: tmp,
            dir,
            door,
            key,
            gh,
            repo: format!("o/{name}"),
        }
    }

    fn tool(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.key), verb, args, None, true)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn file(&self, name: &str, text: &str) {
        let tmp = self.gh.join("answer.tmp");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(tmp, self.gh.join(name)).unwrap();
    }

    fn calls(&self, kind: &str) -> usize {
        std::fs::read_to_string(self.gh.join("calls"))
            .map(|t| t.lines().filter(|l| *l == kind).count())
            .unwrap_or(0)
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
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

    fn status_of(&self, head: &str) -> String {
        self.db()
            .query_row(
                "SELECT status FROM pr_watches WHERE head_oid = ?1 ORDER BY id DESC LIMIT 1",
                [head],
                |r| r.get(0),
            )
            .unwrap_or_default()
    }

    /// The one notice to the secretary of a failed CI of pull request 5, with its message id.
    fn failed_notice(&self) -> (i64, String) {
        let like = format!("CI failed for {}#5 %", self.repo);
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT id, body FROM messages WHERE recipient = 'secretary' AND body LIKE ?1
                 ORDER BY id",
            )
            .unwrap();
        let rows: Vec<(i64, String)> = stmt
            .query_map([like], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.into_iter().next().unwrap()
    }

    fn start(&self) -> Daemon {
        let before = self.events("dispatcher_started").len();
        let d = Daemon::start(&self.dir);
        wait("makibad to start", || {
            self.events("dispatcher_started").len() > before
        });
        d
    }

    /// CI at A of pull request 5: the failed Actions jobs `acceptance` (501, its log `log`) and
    /// `test` (502, an ordinary failure), and a passed `fmt`; then the pull request is recorded
    /// and makibad runs until the watch concludes.
    fn ci_failed_with(&self, log: &str) {
        let runs = [
            actions_failed(&self.repo, "acceptance", 501),
            actions_failed(&self.repo, "test", 502),
            json!({"name": "fmt", "status": "completed", "conclusion": "success"}),
        ];
        let text: String = runs.iter().map(|l| format!("{l}\n")).collect();
        self.file(&format!("{A}.check-runs"), &text);
        let steps = json!({"steps": [{"name": "Run", "number": 1, "conclusion": "failure",
                                       "started_at": "2026-11-23T10:00:00Z",
                                       "completed_at": "2026-11-23T10:00:59Z"}]});
        self.file("job-501", &format!("{steps}\n"));
        self.file("job-502", &format!("{steps}\n"));
        self.file("logs-501", log);
        self.file("logs-502", &test_log());
        self.tool(
            "pr",
            json!({"state": "opened", "repo": self.repo, "pr": 5, "head": A, "task": "t1"}),
        );
        let d = self.start();
        wait("the watch to conclude", || self.status_of(A) == "completed");
        drop(d);
        // The stand-in base holds no terminal of `t1`, so makibad's start took the run as lost;
        // the merge request is the secretary's for a run at work.
        self.db()
            .execute("UPDATE runs SET status = 'in_use' WHERE task_id = 't1'", [])
            .unwrap();
    }

    /// The secretary's merge request at A, after the stand-in answers `pr view` with head A.
    fn merge_request(&self) -> Value {
        self.file(
            "pr-view",
            &format!(
                "{}\n",
                json!({"number": 5, "url": "https://github.com/o/x/pull/5",
                       "baseRefName": "main", "headRefOid": A})
            ),
        );
        // Issue 2021: the PR watch's `queue_readiness` `ready` of A, which a merge request at
        // that head needs.
        let w = StateWriter::open(&self.dir.join("state.db")).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 5, "head_oid": A,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
        self.tool(
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 5, "head": A}),
        )
    }

    fn ci_passed_again(&self) {
        let w = StateWriter::open(&self.dir.join("state.db")).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 5, "head_oid": A,
                                  "status": "passed", "fail_count": 0, "pending_count": 0,
                                  "total_checks": 3, "probe_attempts": 1})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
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

fn actions_failed(repo: &str, name: &str, id: i64) -> Value {
    json!({"id": id, "name": name, "status": "completed", "conclusion": "failure",
           "app": "github-actions",
           "url": format!("https://github.com/{repo}/actions/runs/9/job/{id}")})
}

/// `lines` as a job log: each with the runner's timestamp.
fn stamped(lines: &[&str]) -> String {
    lines.iter().map(|l| format!("{STAMP} {l}\n")).collect()
}

/// An ordinary failed test job's log, long enough to fill its part of the notice.
fn test_log() -> String {
    let mut lines: Vec<String> = (1..=200)
        .map(|i| format!("---- case_{i} stdout ---- error: assertion failed at tests/t.rs:{i}"))
        .collect();
    lines.push("##[error]Process completed with exit code 101.".into());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    stamped(&refs)
}

const REASON: &str = "acceptance-check: test helper tests/common/mod.rs changed after the test commit; it is neither declared nor a test helper";
const KEPT_ONLY: &str = "acceptance-check: test commit 1234567 declares only Acceptance-Kept (tests/a.rs); at least one Acceptance-Test must fail at the test commit";

// ---- the reader -----------------------------------------------------------------------------

fn read(org: &Org, entries: &[Value]) -> Option<Vec<String>> {
    not_approvable_lines(
        &init().join("gh").display().to_string(),
        &org.repo,
        entries,
        &AtomicBool::new(false),
    )
}

#[test]
fn the_reader_keeps_the_reasons_and_leaves_out_the_progress() {
    let org = Org::new("reader");
    org.file(
        "logs-601",
        &stamped(&[
            "running the acceptance check",
            "acceptance-check: test commit 1234567 declares: tests/a.rs",
            "acceptance-check: test commit 1234567 declares as kept: tests/b.rs",
            KEPT_ONLY,
            "acceptance-check: tests/h.rs is a declared test helper (protected, not run)",
            "acceptance-check: building tests at 1234567 in target folder /w/target",
            "acceptance-check: tests/a.rs fails at the test commit (expected)",
            "acceptance-check: tests/c.rs does not compile at the test commit (expected: counts as failing)",
            "acceptance-check: tests/b.rs (kept) passes at the test commit (expected)",
            "    acceptance-check: x",
            REASON,
            "acceptance-check: tests/a.rs passes at head",
            "acceptance-check: approvable changed tests/a.rs",
            NA,
            "acceptance-check: approvals not read: a failure is not approvable",
            "ACCEPTANCE: fail",
        ]),
    );
    assert_eq!(
        read(&org, &[actions_failed(&org.repo, "acceptance", 601)]),
        Some(vec![
            KEPT_ONLY.to_string(),
            REASON.to_string(),
            NA.to_string()
        ])
    );

    // Past 20 kept lines: the first 19, how many more, and the `not approvable` line.
    let many: Vec<String> = (1..=30)
        .map(|i| format!("acceptance-check: declared path tests/p{i}.rs at head 1234567"))
        .collect();
    let mut log: Vec<&str> = many.iter().map(String::as_str).collect();
    log.push(NA);
    org.file("logs-602", &stamped(&log));
    let got = read(&org, &[actions_failed(&org.repo, "acceptance", 602)]).unwrap();
    let mut want: Vec<String> = many[..19].to_vec();
    want.push("(11 more acceptance-check lines are in the job's log)".into());
    want.push(NA.into());
    assert_eq!(got, want);

    // No `not approvable` line, no log, no acceptance job: nothing.
    org.file(
        "logs-603",
        &stamped(&["acceptance-check: approvable changed tests/a.rs"]),
    );
    assert_eq!(
        read(&org, &[actions_failed(&org.repo, "acceptance", 603)]),
        None
    );
    assert_eq!(
        read(&org, &[actions_failed(&org.repo, "acceptance", 699)]),
        None
    );
    assert_eq!(read(&org, &[actions_failed(&org.repo, "test", 601)]), None);
}

// ---- end to end: the record, the notice and the refusal ----------------------------------------

#[test]
fn the_lines_are_recorded_named_in_the_notice_and_in_the_refusal() {
    let org = Org::new("named");
    org.ci_failed_with(&stamped(&[
        "acceptance-check: test commit 1234567 declares: tests/a.rs",
        REASON,
        NA,
        "ACCEPTANCE: fail",
    ]));
    let want = json!([REASON, NA]);

    let done = org.events("ci_completed");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0]["status"], json!("failed"));
    assert_eq!(done[0]["acceptance_check"], want);

    let (_, body) = org.failed_notice();
    let sentence = format!(
        "The acceptance check found this head not approvable, so the merge gate refuses it; its lines: {REASON}; {NA}."
    );
    let at = body
        .find(&sentence)
        .unwrap_or_else(|| panic!("no sentence in:\n{body}"));
    let excerpt = body.find("Failed job").expect("the log's excerpt");
    assert!(at < excerpt, "{body}");
    assert!(
        body.chars().count() <= BODY_LIMIT,
        "{}",
        body.chars().count()
    );

    let answer = org.merge_request();
    assert!(org.calls("pr-view") > 0, "the gate was asked");
    assert_eq!(answer["status"], json!("refused"), "{answer}");
    assert_eq!(answer["verdict"], json!("rejected"), "{answer}");
    assert_eq!(answer["acceptance_check"], want, "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("no project's repository in "),
        "{reason}"
    );
    assert!(
        reason.contains(&format!(
            "The acceptance check's lines recorded with the CI result at {}: {REASON}; {NA}.",
            &A[..12]
        )),
        "{reason}"
    );

    // A later passed result at the same head: the refusal names nothing.
    org.ci_passed_again();
    let answer = org.merge_request();
    assert!(answer.get("acceptance_check").is_none(), "{answer}");
    assert!(
        !answer["reason"]
            .as_str()
            .unwrap_or("")
            .contains("acceptance check's lines"),
        "{answer}"
    );
}

#[test]
fn many_long_lines_keep_the_notice_whole() {
    let org = Org::new("long");
    let long: Vec<String> = (1..=20)
        .map(|i| {
            format!(
                "acceptance-check: kept path tests/{i}{} is not an existing test",
                "x".repeat(260)
            )
        })
        .collect();
    let mut log: Vec<&str> = long.iter().map(String::as_str).collect();
    log.push(NA);
    org.ci_failed_with(&stamped(&log));

    let (id, body) = org.failed_notice();
    assert!(
        body.chars().count() <= BODY_LIMIT,
        "{}",
        body.chars().count()
    );
    assert!(body.contains(NA), "{body}");
    assert!(
        body.contains("more in the CI result's record and the job's log)"),
        "{body}"
    );
    assert!(body.contains("Failed job"), "{body}");
    let wrapped = wrap(id, "makibad", "notice", &body);
    assert!(!wrapped.contains("[cut:"), "{wrapped}");
}

#[test]
fn approvable_records_only_name_nothing() {
    let org = Org::new("plain");
    org.ci_failed_with(&stamped(&[
        "acceptance-check: approvable changed tests/a.rs",
        "ACCEPTANCE: fail",
    ]));
    let done = org.events("ci_completed");
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(done[0].get("acceptance_check").is_none(), "{done:?}");
    let (_, body) = org.failed_notice();
    assert!(!body.contains("not approvable"), "{body}");

    let answer = org.merge_request();
    assert_eq!(answer["status"], json!("refused"), "{answer}");
    assert!(answer.get("acceptance_check").is_none(), "{answer}");
    assert!(
        !answer["reason"]
            .as_str()
            .unwrap_or("")
            .contains("acceptance check's lines"),
        "{answer}"
    );
}
