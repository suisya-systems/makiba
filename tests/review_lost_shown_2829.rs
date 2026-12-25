//! Issue 2829, beside `tests/review_unrecorded_2829.rs`: what the person and the secretary are
//! shown of a diff round whose answer was lost. With no earlier answer the merge entry names the
//! loss too, so an approval of an entry shown before it does not land the head. The notice of
//! Issue 2078, which cannot know whether a round still runs, does not call one with no end lost.
//!
//! The world is that of `tests/gate_major_left_ways_2810.rs`, cut down. A lost round is a start
//! in the ledger with no answer: no reader runs here.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::crosscheck::Crosscheck;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::Places;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
    id=PR_*) name=${a#id=PR_} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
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

/// One project under `human`: pull request 7 of task `p`, one commit that changes `calc.py`, told
/// ready with CI passed.
struct Case {
    tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    worker: String,
    base: String,
    head: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let db = tmp.path().join("state/state.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let w = StateWriter::open(&db).unwrap();
        for task in ["p", "c1"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, 'p-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
                   FROM runs WHERE task_id = 'p'",
                [],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let run = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 'p'", [], |r| r.get(0))
            .unwrap();
        let agent = makiba::spec::worker_agent_id("p");
        let worker = issue_key(&w, Role::Worker, &agent, Some(run), Some("p-s1")).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            worker,
            base: String::new(),
            head: String::new(),
        };
        c.commit("calc", "calc.py", "A = 1\n");
        c.commit("check", ".github/acceptance-check", "acceptance\n");
        c.base = c.commit("ci", ".github/workflows/ci.yml", "on: push\n");
        let repos = home.join("repos");
        git_in(&repos, &["clone", "-q", c.origin.to_str().unwrap(), name]);
        let clone = repos.join(name);
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let instead = format!("url.{}.insteadOf", c.origin.display());
        git_in(&clone, &["config", &instead, &url]);
        c.git(&["checkout", "-q", "-b", "feature", "main"]);
        c.head = c.commit("The change", "calc.py", "A = 2\n");
        c.publish();
        c
    }

    /// Gives `p` a repository of its own, as a launch does; its worktree.
    fn own_repository(&self) -> PathBuf {
        let state = self.db.parent().unwrap();
        let worktree = self.tmp.path().join("workers/p");
        makiba::daemon::run_repo::create(
            &init().join("repos").join(&self.repo[2..]),
            &makiba::daemon::run_repo::dir(&state.join("settings"), "p"),
            &worktree,
            "makiba/p",
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        self.conn()
            .execute(
                "UPDATE run_launch SET worktree = ?1",
                [worktree.to_str().unwrap()],
            )
            .unwrap();
        worktree
    }

    /// Task `c1`'s open pull request 11 with its test commit alone.
    fn other_task(&self) {
        self.git(&["checkout", "-q", "-b", "c1", "main"]);
        let msg = "test: c1\n\nAcceptance-Test: tests/test_c1.py";
        let test = "def test_c1():\n    assert False\n";
        let head = self.commit(msg, "tests/test_c1.py", test);
        self.git(&["update-ref", "refs/pull/11/head", &head]);
        prwatch::register(&self.writer(), "pr_opened", "c1", &self.repo, 11, &head).unwrap();
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, path: &str, content: &str) -> String {
        let dest = self.origin.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, content).unwrap();
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn append(&self, kind: &str, payload: Value) -> i64 {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("p"),
                ..Default::default()
            })
            .unwrap()
    }

    /// Pull request 7 at the head, its CI passed there, told ready.
    fn publish(&self) {
        let head = &self.head;
        self.git(&["update-ref", "refs/pull/7/head", head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        prwatch::register(&self.writer(), "pr_opened", "p", &self.repo, 7, head).unwrap();
        let run = json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                         "completed_at": T1, "suite": 1});
        let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
        for (kind, line) in [("check-runs", run), ("runs", made)] {
            std::fs::write(self.gh.join(format!("{head}.{kind}")), format!("{line}\n")).unwrap();
        }
        self.append(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": "passed",
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "p",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    /// The start of diff round `round` of the head, with no end and no answer; its event.
    fn start(&self, round: i64) -> i64 {
        self.append(
            "codex_round_started",
            json!({"task": "p", "mode": "diff", "round": round, "allowed": 3,
                   "base": self.base, "head": self.head, "ended_recorded": true}),
        )
    }

    /// The end of the round `start`, with no answer beside it.
    fn end(&self, start: i64, round: i64) {
        self.append(
            "codex_round_ended",
            json!({"task": "p", "mode": "diff", "round": round, "head": self.head,
                   "started": start, "verdict": "not-established", "cause": "unrecorded",
                   "counted": false}),
        );
    }

    /// The round `start` was answered as passed, with nothing found.
    fn passed(&self, start: i64) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": self.head, "started": start,
                            "text": "FINDINGS: blocker=0 major=0 minor=0",
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    makiba::spec::worker_agent_id("p"),
                    json!({"result": answer}).to_string(),
                ],
            )
            .unwrap();
    }

    fn request(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn context(&self, id: &Value) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id.as_i64().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn approve(&self, id: &Value, shown: &Value) -> Result<Value, DoorError> {
        let args = json!({"action": "approve", "id": id, "shown": shown});
        self.door
            .handle(Some(&self.person), "merge", args, None, false)
    }

    fn count(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn lost(&self, start: i64, round: i64) -> String {
        format!(
            "diff round {round} of {} (start {start}) was not recorded; a later diff round must pass",
            &self.head[..12]
        )
    }

    /// The notice of a landing that touches the head, once its check has ended.
    fn told_of_a_landing(&self) -> String {
        self.other_task();
        let places = Places {
            workers: self.tmp.path().join("workers"),
            docs: self.tmp.path().join("docs"),
            repos: init().join("repos"),
            settings: self.tmp.path().join("state/settings"),
            state_db: self.db.clone(),
        };
        let mut check = Crosscheck::new(places).every(Duration::ZERO);
        let w = self.writer();
        let since = Instant::now();
        while self.count("crosscheck_ended") == 0 {
            assert!(since.elapsed() < WAIT, "the check never ended");
            check.pass(&w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        self.conn()
            .query_row(
                "SELECT body FROM messages
                 WHERE recipient = 'secretary' AND body LIKE '%Landing %'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The task's first diff round is lost after the entry was shown: the state stays `none`, the
/// approval of what was shown lands nothing, and the entry then names the loss beside it.
#[test]
fn an_entry_shown_before_the_first_round_was_lost_is_shown_again() {
    let c = Case::new("rls-first");
    let v = c.request();
    assert_eq!(v["status"], "pending", "{v}");
    let id = &v["pending_id"];
    let shown = c.context(id);
    let none = format!("review of {}: none (no diff review was run)", &c.head[..12]);
    let has = |context: &Value, line: &str| {
        let warnings = context["warnings"].as_array().unwrap();
        warnings.contains(&json!(line))
    };
    assert!(has(&shown, &none), "{shown}");

    let start = c.start(1);
    c.end(start, 1);
    let r = c.approve(id, &shown["text_sum"]);
    assert!(r.is_err(), "{r:?}");
    assert_eq!(c.count("merge_attempted"), 0);
    let now = c.context(id);
    assert!(has(&now, &none), "{now}");
    let lost = format!("review of {}: {}", &c.head[..12], c.lost(start, 1));
    assert!(has(&now, &lost), "{now}");
    let landed = c.approve(id, &now["text_sum"]).unwrap();
    assert_eq!(landed["status"], "accepted", "{landed}");
}

/// The done report's review line calls a round lost once it ended with no answer, and not before:
/// it may still run.
#[test]
fn the_done_report_calls_no_round_lost_that_may_still_run() {
    let mut c = Case::new("rls-done");
    c.head = git_in(&c.own_repository(), &["rev-parse", "HEAD"]);
    c.passed(c.start(1));
    let start = c.start(2);
    let report = || -> String {
        let args = json!({"state": "done", "task": "p", "text": "all done",
                          "lessons": "Lessons: none matched"});
        c.door
            .handle(Some(&c.worker), "report", args, None, true)
            .unwrap_or_else(|e| panic!("report: {e:?}"));
        c.conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'report_done' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let body = report();
    let passed = format!("review of {}: passed by codex", &c.head[..12]);
    assert!(body.contains(&passed), "{body}");
    c.end(start, 2);
    let body = report();
    assert!(body.contains(&c.lost(start, 2)), "{body}");
}

/// makibad's own requests and its PR watch go through a door of their own: it knows the round the
/// agents' door runs, so the head stays as the round before left it. A door that does not know it,
/// as after a restart, takes the round for a lost one.
#[test]
fn the_other_door_of_makibad_calls_no_running_round_lost() {
    let c = Case::new("rls-doors");
    c.passed(c.start(1));
    let worktree = c.own_repository();
    std::fs::write(worktree.join("calc.py"), "A = 3\n").unwrap();
    git_in(&worktree, &["commit", "-q", "-a", "-m", "More"]);
    let bin = c.tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // The reader says that it runs and waits; the boundary runs its command alone.
    common::exe::write(
        &bin.join("codex"),
        "#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n: > \"$0.runs\"\ni=0\n\
         while [ ! -e \"$0.go\" ] && [ $i -lt 1200 ]; do sleep 0.02; i=$((i + 1)); done\nexit 1\n",
    );
    common::exe::write(&bin.join("claude"), "#!/bin/sh\nexit 1\n");
    common::exe::write(
        &bin.join("bwrap"),
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\n\"$@\"\nexit $?\n",
    );
    let door = || Door::new(c.writer(), Arc::new(Stub::new()), "claude_code".into());
    let agents = door()
        .with_review_programs(bin.join("codex"), bin.join("claude"))
        .with_review_boundary(bin.join("bwrap"))
        .with_review_waits(vec![]);
    let own = door().with_rounds(agents.rounds());
    let state = |door: &Door| {
        let args = json!({"repo": c.repo, "pr": 7, "head": c.head});
        let v = door
            .handle(Some(&c.person), "gate", args, None, false)
            .unwrap_or_else(|e| panic!("gate: {e:?}"));
        v["review"]["state"].clone()
    };
    std::thread::scope(|s| {
        let round = s.spawn(|| {
            let args = json!({"kind": "diff"});
            agents.handle(Some(&c.worker), "review", args, None, true)
        });
        let since = Instant::now();
        while !bin.join("codex.runs").exists() && !round.is_finished() {
            assert!(since.elapsed() < WAIT, "the reader never ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        let (known, unknown) = (state(&own), state(&door()));
        std::fs::write(bin.join("codex.go"), "").unwrap();
        let r = round.join().unwrap();
        assert_eq!(c.count("codex_round_started"), 2, "{r:?}");
        assert_eq!(known, "passed");
        assert_eq!(unknown, "not-established");
    });
}

/// A round with no end may still run: the notice does not say that its answer was lost. One that
/// ended with no answer is named.
#[test]
fn the_notice_of_a_landing_calls_no_round_lost_that_may_still_run() {
    for ended in [false, true] {
        let c = Case::new(if ended { "rls-ended" } else { "rls-runs" });
        c.passed(c.start(1));
        let start = c.start(2);
        if ended {
            c.end(start, 2);
        }
        c.append(
            "config_set",
            json!({"project": c.repo[2..], "key": "merge_approval_mode", "value": "acceptance"}),
        );
        let told = c.told_of_a_landing();
        assert_eq!(told.contains(&c.lost(start, 2)), ended, "{told}");
    }
}
