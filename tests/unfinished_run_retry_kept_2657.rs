//! Issue 2657: what makibad's request after a refusal for an unfinished run leaves behind when it
//! cannot be judged. A read of GitHub that fails, and a request the door takes back, use up nothing:
//! the head is asked for again, once. A request that saw the hour over is taken back when a newer CI
//! result has started the hour again before the door records it.
//!
//! The harness is `tests/unfinished_run_asks_nobody_2657.rs`'s, trimmed to one pull request (that
//! file keeps its own), with a stand-in `gh` whose reads of the API fail while a file `fail` exists.
//! The request the door takes back is made straight at the door (`merge_by_makibad`), as the pass's
//! thread makes it, so that no race is needed.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
use makiba::daemon::door::Door;
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// The stand-in for `gh`: `pr view` prints `view.<n>`, a job's log `log`, the workflow runs of a
/// commit `going`, its checks `surface`; every other read of the API answers nothing.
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
if [ -e "$d/fail" ]; then echo "HTTP 502" >&2; exit 1; fi
case "$ep" in
  */actions/jobs/*/logs) cat "$d/log" ;;
  *check-runs?filter=all*) ;;
  *check-runs*) cat "$d/surface" ;;
  *event=pull_request*) ;;
  */actions/runs*) cat "$d/going" ;;
esac
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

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

struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    head: String,
}

impl Case {
    /// PR 7 of the range task `t1`: its CI is recorded as failed in `acceptance` alone, another
    /// check failed too, one workflow run is still open, and makibad's first request was refused
    /// for it.
    fn refused(name: &str) -> Case {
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
        commit(
            "base",
            &[
                ("src/lib.rs", "pub fn answer() -> u32 { 41 }\n"),
                (".github/acceptance-check", "acceptance\n"),
                (".github/workflows/ci.yml", "on: pull_request\n"),
                ("scripts/acceptance-check.sh", "#!/bin/sh\necho base\n"),
            ],
        );
        let clone = home.join("repos").join(name);
        git_in(
            &home.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let instead = format!("url.{}.insteadOf", origin.display());
        git_in(&clone, &["config", &instead, &url]);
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
        git(&["update-ref", "refs/pull/7/head", &head]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let repo = format!("o/{name}");
        let view = json!({"number": 7, "url": format!("https://github.com/{repo}/pull/7"),
                          "baseRefName": "main", "headRefOid": head,
                          "headRefName": "makiba/t1"});
        std::fs::write(gh.join("view.7"), view.to_string()).unwrap();
        std::fs::write(gh.join("log"), "").unwrap();
        let check = |name: &str, id: i64| {
            json!({"name": name, "status": "completed", "conclusion": "failure", "id": id,
                   "app": "github-actions"})
        };
        std::fs::write(
            gh.join("surface"),
            format!("{}\n{}\n", check("acceptance", 501), check("tests", 502)),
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
        let sql = w.conn();
        sql.execute("UPDATE projects SET origin_url = ?1", [&url])
            .unwrap();
        sql.execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT max(id) FROM projects), '[1]', 1, 5, 'h', 'secretary',
                     'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [],
        )
        .unwrap();
        sql.execute(
            "UPDATE runs SET range_id = (SELECT max(id) FROM ranges)",
            [],
        )
        .unwrap();
        sql.execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             SELECT id, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified' FROM runs",
            [],
        )
        .unwrap();
        sql.execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
             SELECT ?1, 7, ?2, id, 'completed', 'failed', strftime('%Y-%m-%dT%H:%M:%fZ','now')
               FROM runs",
            [&repo, &head],
        )
        .unwrap();
        let review = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        sql.execute(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            [
                makiba::spec::worker_agent_id("t1"),
                json!({"result": review}).to_string(),
            ],
        )
        .unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let c = Case {
            _tmp: tmp,
            repo,
            gh,
            db,
            door,
            head,
        };
        c.a_run_is_open(true);
        c.ci_failed();
        c.append(
            "acceptance_approvable",
            json!({"repo": c.repo, "pr": 7, "head_oid": c.head}),
        );
        c.settle(1, "the first request");
        assert_eq!(c.judged(), 1);
        assert_eq!(c.questions(), [] as [String; 0]);
        c
    }

    fn a_run_is_open(&self, open: bool) {
        let status = if open { "in_progress" } else { "completed" };
        std::fs::write(
            self.gh.join("going"),
            format!("{}\n", json!({"status": status})),
        )
        .unwrap();
    }

    fn github_fails(&self, fails: bool) {
        let file = self.gh.join("fail");
        if fails {
            std::fs::write(file, "").unwrap();
        } else {
            std::fs::remove_file(file).unwrap();
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn append(&self, kind: &str, payload: Value) {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
    }

    fn ci_failed(&self) {
        self.append(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": self.head, "status": "failed",
                   "fail_count": 1, "pending_count": 0, "total_checks": 2, "probe_attempts": 1}),
        );
    }

    /// The wait began two hours ago.
    fn the_hour_is_over(&self) {
        self.conn()
            .execute(
                "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours')
                 WHERE kind IN ('ci_completed', 'acceptance_gate')",
                [],
            )
            .unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn requests(&self) -> i64 {
        self.count("SELECT count(*) FROM commands WHERE verb = 'merge' AND actor = 'makibad'")
    }

    fn judged(&self) -> i64 {
        self.count("SELECT count(*) FROM events WHERE kind = 'acceptance_gate'")
    }

    fn questions(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db.prepare("SELECT question FROM pending").unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Run the passes of a makibad started now until none of its requests is in flight and each is
    /// recorded; then assert that it has made `n` in all.
    fn settle(&self, n: i64, when: &str) {
        let mut m = AutoMerge::new(Arc::clone(&self.door), Duration::ZERO);
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        // A hang watchdog only: the pass reports the request's end itself.
        let deadline = Instant::now() + Duration::from_secs(30);
        while m.in_flight() > 0 {
            assert!(Instant::now() < deadline, "{when}: not done within 30 s");
            std::thread::sleep(Duration::from_millis(20));
            m.pass(&w).unwrap();
        }
        assert_eq!(self.requests(), n, "{when}");
    }

    /// The request the pass's thread makes after the head's newest refusal, having read `finished`.
    fn ask_after_the_refusal(&self, finished: Value) -> Result<Value, String> {
        let gate = self.count("SELECT max(id) FROM events WHERE kind = 'acceptance_gate'");
        let auto = json!({"task": "t1", "readiness": null, "since": "2026-11-05T01:00:00.000Z",
                          "approvable": null, "after_ms": 0, "waited_ms": 0, "after_ci": gate,
                          "ci_finished": finished});
        self.door
            .merge_by_makibad(&self.repo, 7, &self.head, auto)
            .map_err(|e| format!("{e:?}"))
    }
}

#[test]
fn a_newer_ci_result_before_the_door_records_the_request_takes_it_back() {
    let c = Case::refused("kept1");
    c.the_hour_is_over();
    // The pass saw the hour over; the result comes before the door's last check.
    c.ci_failed();
    let answer = c.ask_after_the_refusal(json!(false));
    assert!(answer.is_err(), "recorded within the new hour: {answer:?}");
    assert_eq!((c.requests(), c.judged()), (1, 1));

    // Nothing is used up: the new hour ends in one question.
    c.the_hour_is_over();
    c.settle(2, "after the new hour");
    assert_eq!(c.questions().len(), 1);
}

#[test]
fn a_run_that_finishes_after_the_hour_while_the_gate_judges_is_judged_as_it_is_now() {
    let c = Case::refused("kept2");
    c.the_hour_is_over();
    // The pass read the run as open, and the gate reads it as finished.
    c.a_run_is_open(false);
    let answer = c.ask_after_the_refusal(json!(false)).unwrap();
    assert_eq!(answer["status"], json!("refused"), "{answer}");
    let asked = c.questions();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].contains("another check than the acceptance check failed"),
        "{asked:?}"
    );
}

#[test]
fn a_failed_read_before_the_hour_uses_up_nothing() {
    let c = Case::refused("kept3");
    c.a_run_is_open(false);
    c.github_fails(true);
    c.settle(1, "GitHub cannot be read");
    // The runs were read as finished, and GitHub failed when the gate judged.
    let answer = c.ask_after_the_refusal(json!(true));
    assert!(answer.is_err(), "{answer:?}");
    assert_eq!((c.requests(), c.judged()), (1, 1));
    assert_eq!(c.questions(), [] as [String; 0]);

    c.github_fails(false);
    c.settle(2, "GitHub can be read again");
    c.settle(2, "asked once");
    assert_eq!(c.questions().len(), 1);
}

#[test]
fn github_unread_past_the_hour_is_the_persons_one_question() {
    let c = Case::refused("kept4");
    c.github_fails(true);
    c.the_hour_is_over();
    c.settle(2, "after the hour");
    let asked = c.questions();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("could not be read"), "{asked:?}");
    c.settle(2, "asked once");
    assert_eq!(c.questions().len(), 1);
}
