//! Issue 817: the attempt scout (Issue 427) follows the head's current registration, not the run
//! the watch row of the head was first made for.
//!
//! Run `ta` records a pull request's head and its first CI attempt fails. Run `tb` records the
//! same head of the same pull request (with the same repository spelling, or another case of it):
//! the row of the head is reused and keeps `ta` as its run. `ta` then moves to another pull
//! request. A newer attempt at the head is still taken up, for `tb`, and its result recorded.
//!
//! The daemon runs in this process on the stand-in base, and `makiba pr` is the door's verb called
//! through `Door::handle` with the secretary's key. `gh` is a stand-in script (`MAKIBA_GH`): it
//! answers the calls the watch makes from files in a folder named by the repository, read in
//! lower case. A workflow runs call whose `--jq` reads `run_attempt` is an attempts call,
//! answered from `<oid>.attempts`; any other runs call from `<oid>.runs`.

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
# gh api --paginate <endpoint> --jq <expr>: the answer is the file of that call, if any.
ep="$3"
jq="$5"
case "$ep" in
  repos/*/commits/*/check-runs*) kind=check-runs ;;
  repos/*/commits/*/status*) kind=status ;;
  repos/*/actions/runs*)
    case "$jq" in
      *run_attempt*) kind=attempts ;;
      *) kind=runs ;;
    esac ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
path=${ep#repos/}; owner=${path%%/*}; rest=${path#*/}; name=${rest%%/*}; rest=${rest#*/}
dir="$FAKE_GH_DIR/$(printf '%s' "${owner}_${name}" | tr 'A-Z' 'a-z')"
case "$kind" in
  runs|attempts) oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) oid=${rest#commits/}; oid=${oid%%/*} ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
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
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "3000");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// One organization's folder with `state.db`, runs `ta` and `tb` and the secretary's key.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    /// What the stand-in answers for this repository.
    gh: PathBuf,
    repo: String,
}

impl Org {
    /// `repo` is `o/<name>` (`name` in lower case); the stand-in's folder for it is made empty.
    fn new(name: &str) -> Org {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        for task in ["ta", "tb"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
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

    /// `pr opened` of `repo#number` at `head` for `task`.
    fn opened(&self, task: &str, repo: &str, number: i64, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.key),
                "pr",
                json!({"state": "opened", "repo": repo, "pr": number, "head": head, "task": task}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pr opened for {task}: {e:?}"))
    }

    /// The answer of one call of the stand-in for `head`: the lines `gh --jq` would print.
    fn answer(&self, head: &str, call: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        self.raw(head, call, &text);
    }

    /// The same, as the text itself (`--jq` prints a string without quotes).
    fn raw(&self, head: &str, call: &str, text: &str) {
        write_atomic(&self.gh, &format!("{head}.{call}"), text);
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
    }

    /// `(status, conclusion)` of the watch of `head`.
    fn row(&self, head: &str) -> (String, Option<String>) {
        self.db()
            .query_row(
                "SELECT status, conclusion FROM pr_watches WHERE head_oid = ?1",
                [head],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or_default()
    }

    /// `(id, task of its run)` of the watch of `head`.
    fn row_run(&self, head: &str) -> (i64, Option<String>) {
        self.db()
            .query_row(
                "SELECT w.id, r.task_id FROM pr_watches w LEFT JOIN runs r ON r.id = w.run_id
                 WHERE w.head_oid = ?1",
                [head],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// `(payload, task of its run)` of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<(Value, Option<String>)> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT e.payload_json, r.task_id FROM events e LEFT JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = ?1 ORDER BY e.id",
            )
            .unwrap();
        stmt.query_map([kind], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .unwrap()
        .map(|t| {
            let (p, task) = t.unwrap();
            (serde_json::from_str(&p).unwrap(), task)
        })
        .collect()
    }

    /// Start `makibad` and wait until it is subscribed and its first `Resync` is rebuilt.
    fn start(&self) -> Daemon {
        let before = self.events("dispatcher_started").len();
        let resynced = self.events("base_resynced").len();
        let d = Daemon::start(&self.dir);
        wait("makibad to start", || {
            self.events("dispatcher_started").len() > before
                && self.events("base_resynced").len() > resynced
        });
        d
    }
}

fn write_atomic(dir: &Path, name: &str, text: &str) {
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(tmp, dir.join(name)).unwrap();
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

/// Wait for `ok`; the cap is only a hang watchdog.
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

fn check(name: &str, conclusion: &str) -> Value {
    json!({"name": name, "status": "completed", "conclusion": conclusion})
}

/// Workflow run 11 at `attempt`, completed.
fn a11(attempt: i64) -> Value {
    json!({"id": 11, "run_attempt": attempt, "status": "completed"})
}

/// `ta` records `o/<name>#5` at A and its first attempt fails; `tb` records the same head with
/// `tb_repo`'s spelling; when `ta_moves`, `ta` then moves to `o/<name>#6` at B, else both runs
/// still follow #5. Attempt 2 of run 11 at A then passes, recorded by nobody: the scout takes the
/// head up for `tb`, the run that recorded it last, and records the result.
fn later_registration_is_scouted(name: &str, tb_repo: &str, ta_moves: bool) {
    let org = Org::new(name);
    let _d = org.start();
    org.answer(
        A,
        "check-runs",
        &[check("build", "failure"), check("lint", "success")],
    );
    org.raw(A, "runs", "completed\n");
    org.answer(A, "attempts", &[a11(1)]);
    assert_eq!(
        org.opened("ta", &org.repo, 5, A)["status"],
        json!("watching")
    );
    wait("the first decision", || org.row(A).0 == "completed");
    let done = org.events("ci_completed");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0].0["status"], json!("failed"));

    // `tb` records the same head: the row is reused and keeps `ta` as its run.
    let id = org.row_run(A).0;
    let r = org.opened("tb", tb_repo, 5, A);
    assert_eq!(r["watch_id"], json!(id), "{r}");
    assert_eq!(org.row_run(A), (id, Some("ta".into())));

    // `ta` moves to another pull request; its head has nothing at GitHub yet.
    if ta_moves {
        org.opened("ta", &org.repo, 6, B);
    }

    // Attempt 2 of run 11 at A passed; nobody records it.
    org.answer(
        A,
        "check-runs",
        &[check("build", "success"), check("lint", "success")],
    );
    org.answer(A, "attempts", &[a11(2)]);
    wait("the newer attempt's result at A", || {
        org.row(A) == ("completed".into(), Some("passed".into()))
    });
    let rerun = org.events("ci_rerun");
    assert_eq!(rerun.len(), 1, "{rerun:?}");
    assert_eq!(rerun[0].0["watch_id"], json!(id));
    assert_eq!(rerun[0].0["head_oid"], json!(A));
    assert_eq!(rerun[0].0["run_id"], json!(11));
    assert_eq!(rerun[0].0["run_attempt"], json!(2));
    assert_eq!(rerun[0].1.as_deref(), Some("tb"), "{rerun:?}");
    assert_eq!(org.row_run(A), (id, Some("tb".into())));
    let done: Vec<_> = org
        .events("ci_completed")
        .into_iter()
        .filter(|(v, _)| v["head_oid"] == json!(A))
        .collect();
    assert_eq!(done.len(), 2, "{done:?}");
    assert_eq!(done[1].0["status"], json!("passed"));
}

#[test]
fn a_head_two_runs_recorded_is_scouted_for_the_later_one_after_the_first_moves_on() {
    later_registration_is_scouted("same", "o/same", true);
}

#[test]
fn the_same_holds_when_the_later_run_spells_the_repository_in_another_case() {
    later_registration_is_scouted("case", "O/Case", true);
}

#[test]
fn while_both_runs_follow_the_head_it_is_scouted_for_the_one_that_recorded_it_last() {
    later_registration_is_scouted("both", "o/both", false);
}
