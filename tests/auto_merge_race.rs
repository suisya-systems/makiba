//! Issue 872: makibad's own merge request (Issue 844, docs/design/auto-merge.md) against a change
//! committed while the gate reads GitHub with the lock released.
//!
//! A refusal of the door's `merge_check` in the final transaction (the head's readiness turned
//! `hold`, or an update started) records nothing, so it does not latch the head: once the head
//! waits again, makibad asks for it. A hold made and lifted while the gate reads restarts the
//! wait, and the final transaction measures the set time from that restart.
//!
//! The harness is `tests/auto_merge.rs`'s: a local origin publishes `refs/pull/<n>/head`, the
//! project's clone sits in the repositories folder, and `gh` is a stand-in script (`MAKIBA_GH`)
//! that answers from files of the case's folder and, while the case's folder holds `wait`, writes
//! `reached` and waits for `wait` to go. Every case runs under `merge_approval_mode` `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::door::{Door, issue_key};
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

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for `gh`, as `tests/merge_act.rs`'s, with one addition: while the case's folder
/// holds `wait`, a call first writes `reached` and waits for `wait` to go (each case changes the
/// ledger while makibad's request is in the gate).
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
echo "$*" >> "$dir/calls"
if [ -e "$dir/wait" ]; then
  : > "$dir/reached"
  while [ -e "$dir/wait" ]; do sleep 0.05; done
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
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

/// One pull request's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    base: String,
    /// The pull request's head, judged.
    head: String,
}

impl Case {
    /// PR 7 of task `t1` at head H: the test commit failed CI, H passed it, the worker's last diff
    /// review passed at H, and the run is open, so the gate allows H under `acceptance`; the PR
    /// watch told H ready for the queue.
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        c.commit("fix", &[("calc.py", Some(FIXED))]);
        c.head = c.ci_all(7);
        c.reviewed(7, &c.head);
        c.read(&c.head);
        c.ready(&c.head.clone());
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            match content {
                None => std::fs::remove_file(&dest).unwrap(),
                Some(text) => {
                    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                    std::fs::write(&dest, text).unwrap();
                }
            }
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Publish `head` as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish_at(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// An event written as makibad writes it, outside the door.
    fn append(&self, kind: &str, payload: Value) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap()
    }

    /// A `ci_completed` row.
    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.append(
            "ci_completed",
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1,
                   "probe_attempts": 1}),
        );
    }

    /// Publish HEAD as PR `pr`: every commit of the PR but its head failed the job `test`, the
    /// head passed it, all on base C. Its head.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.publish_at(pr, &head);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer(
                sha,
                "check-runs",
                &[
                    json!({"app": ACTIONS, "name": "test", "conclusion": conclusion, "completed_at": T1, "suite": 1}),
                ],
            );
            self.answer(
                sha,
                "runs",
                &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
            );
            if !ok {
                self.ci(pr, "failed", sha);
            }
        }
        self.ci(pr, "passed", &head);
        head
    }

    /// The code task `t1` has a passed diff review of `reviewed`, and a watch ties it to PR `pr`
    /// at `head`.
    fn reviewed_at(&self, pr: i64, head: &str, reviewed: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": reviewed,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        let t = |sql: &str, p: &[&dyn rusqlite::ToSql]| w.conn().execute(sql, p).unwrap();
        t(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
            &[&run],
        );
        t(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
            &[&self.repo, &pr, &head, &run],
        );
        t(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            &[
                &makiba::spec::worker_agent_id("t1"),
                &json!({"result": answer}).to_string(),
            ],
        );
    }

    fn reviewed(&self, pr: i64, head: &str) {
        self.reviewed_at(pr, head, head);
    }

    /// The GraphQL read of PR 7: open at `head`, on a branch with no merge queue.
    fn read(&self, head: &str) {
        let v = json!({"data": {"repository": {"pullRequest": {
            "id": "PR_x", "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": Value::Null,
            "mergeCommit": Value::Null, "mergedAt": Value::Null,
        }}}});
        std::fs::write(self.gh.join("read.json"), v.to_string()).unwrap();
    }

    /// The PR watch's `queue_readiness` `ready` of `head` (the "can be queued" notice).
    fn ready(&self, head: &str) -> i64 {
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "t1",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        )
    }

    /// The door's answer to the secretary's tool `name` with `args`.
    fn tool(&self, name: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), name, args, None, true)
    }

    fn hold(&self) -> Result<Value, DoorError> {
        self.tool(
            "merge",
            json!({"action": "hold", "repo": self.repo, "pr": 7,
                   "reason": "land another pull request first"}),
        )
    }

    fn lift(&self) -> Result<Value, DoorError> {
        self.tool(
            "merge",
            json!({"action": "lift", "repo": self.repo, "pr": 7}),
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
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

    /// `(actor, status)` of every `merge` request command, oldest first.
    fn merge_requests(&self) -> Vec<(String, String)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT actor, status FROM commands WHERE verb = 'merge'
                 AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn makibad_requests(&self) -> Vec<String> {
        self.merge_requests()
            .into_iter()
            .filter(|(a, _)| a == "makibad")
            .map(|(_, s)| s)
            .collect()
    }

    /// The notices makibad wrote to the secretary that say it asked for a merge itself.
    fn auto_notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' AND body LIKE '%itself%' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Passes of `m` until its requests in flight are over and `done` holds (at most 30 s).
    fn passes_until(&self, m: &mut AutoMerge, done: impl Fn(&Case) -> bool) {
        let w = StateWriter::open(&self.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            if m.in_flight() == 0 && done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "not done within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `n` more passes, each after its requests in flight are over.
    fn more_passes(&self, m: &mut AutoMerge, n: usize) {
        for _ in 0..n {
            self.passes_until(m, |_| true);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Start makibad's request with the stand-in holding its reads, and return once the gate
    /// reads GitHub (the stand-in's mark `reached`). Passes run until the request is in flight.
    fn enter_the_gate(&self, m: &mut AutoMerge) {
        std::fs::write(self.gh.join("wait"), "").unwrap();
        let w = StateWriter::open(&self.db).unwrap();
        // A hang watchdog only: the condition is the mark.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.gh.join("reached").exists() {
            assert!(Instant::now() < deadline, "the gate never read GitHub");
            m.pass(&w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Let the gate's reads go and wait until makibad's request in flight is over.
    fn leave_the_gate(&self, m: &mut AutoMerge) {
        std::fs::remove_file(self.gh.join("wait")).unwrap();
        std::fs::remove_file(self.gh.join("reached")).unwrap();
        self.passes_until(m, |_| true);
    }

    /// The readiness of `head` the PR watch writes when it holds it behind another pull request.
    fn not_ready(&self, head: &str) -> i64 {
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "t1",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "hold", "reason": "behind o/other#8",
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        )
    }
}

// ---- 1. a refusal of merge_check while the gate reads does not latch the head ---------------

#[test]
fn a_readiness_hold_while_the_gate_reads_does_not_latch_the_head() {
    let c = Case::new("race-hold");
    let h = c.head.clone();
    let mut m = AutoMerge::new(Arc::clone(&c.door), Duration::ZERO);
    c.enter_the_gate(&mut m);
    // The PR watch holds the head behind another pull request while the gate reads.
    c.not_ready(&h);
    c.leave_the_gate(&mut m);
    c.more_passes(&mut m, 3);
    assert!(c.makibad_requests().is_empty(), "{:?}", c.merge_requests());
    assert!(c.events("merge_attempted").is_empty());
    assert!(c.events("merge_auto_requested").is_empty());

    // The head is ready again: makibad asks for it.
    c.ready(&h);
    c.passes_until(&mut m, |c| !c.events("merge_auto_requested").is_empty());
    c.more_passes(&mut m, 3);
    assert_eq!(
        c.makibad_requests(),
        ["accepted"],
        "{:?}",
        c.merge_requests()
    );
    let attempts = c.events("merge_attempted");
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0]["head"], json!(h));
    assert_eq!(c.auto_notices().len(), 1, "{:?}", c.auto_notices());
}

#[test]
fn an_update_started_while_the_gate_reads_does_not_latch_the_head() {
    let c = Case::new("race-update");
    // makibad's request, made here as the pass makes it, on a thread this test joins: while the
    // update runs, every later pass's request is refused before the gate, so the pass is not
    // the one to wait on.
    std::fs::write(c.gh.join("wait"), "").unwrap();
    let request = {
        let door = Arc::clone(&c.door);
        let (repo, head) = (c.repo.clone(), c.head.clone());
        std::thread::spawn(move || {
            let auto = json!({"task": "t1", "readiness": Value::Null, "since": T1,
                              "after_ms": 0, "waited_ms": 0});
            door.merge_by_makibad(&repo, 7, &head, auto)
        })
    };
    // A hang watchdog only: the condition is the mark.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !c.gh.join("reached").exists() {
        assert!(Instant::now() < deadline, "the gate never read GitHub");
        std::thread::sleep(Duration::from_millis(20));
    }
    // An update of the task's branch starts while the gate reads.
    let update: i64 = {
        let db = c.conn();
        db.execute(
            "INSERT INTO commands (actor, verb, status, args_json)
             VALUES ('secretary', 'update', 'accepted', ?1)",
            [json!({"task": "t1"}).to_string()],
        )
        .unwrap();
        db.last_insert_rowid()
    };
    std::fs::remove_file(c.gh.join("wait")).unwrap();
    let answer = request.join().unwrap();
    assert!(answer.is_err(), "{answer:?}");
    assert!(c.makibad_requests().is_empty(), "{:?}", c.merge_requests());
    assert!(c.events("merge_attempted").is_empty());

    // The update ends with the head as it was: makibad asks for it.
    let mut m = AutoMerge::new(Arc::clone(&c.door), Duration::ZERO);
    c.conn()
        .execute(
            "UPDATE commands SET status = 'done' WHERE id = ?1",
            [update],
        )
        .unwrap();
    c.passes_until(&mut m, |c| !c.events("merge_auto_requested").is_empty());
    c.more_passes(&mut m, 3);
    assert_eq!(
        c.makibad_requests(),
        ["accepted"],
        "{:?}",
        c.merge_requests()
    );
    assert_eq!(c.events("merge_attempted").len(), 1);
    assert_eq!(c.auto_notices().len(), 1, "{:?}", c.auto_notices());
}

// ---- 2. a hold made and lifted while the gate reads restarts the wait -----------------------

#[test]
fn a_hold_lifted_while_the_gate_reads_restarts_the_wait() {
    // A set time no run of this test reaches: the wait is past it only where the ledger's times
    // are set back.
    const AFTER: Duration = Duration::from_secs(3600);
    const LONG_AGO: &str = "2026-01-01T00:00:00.000Z";
    let c = Case::new("race-lift");
    let h = c.head.clone();
    c.conn()
        .execute(
            "UPDATE events SET occurred_at = ?1 WHERE kind = 'queue_readiness'",
            [LONG_AGO],
        )
        .unwrap();
    let mut m = AutoMerge::new(Arc::clone(&c.door), AFTER);
    c.enter_the_gate(&mut m);
    c.hold().unwrap_or_else(|e| panic!("hold: {e:?}"));
    let lifted = c.lift().unwrap_or_else(|e| panic!("lift: {e:?}"));
    assert_eq!(lifted["status"], json!("lifted"), "{lifted}");
    // The request in the gate ends, and the wait started again at the lift is not over.
    c.leave_the_gate(&mut m);
    c.more_passes(&mut m, 3);
    assert!(c.makibad_requests().is_empty(), "{:?}", c.merge_requests());
    assert!(c.events("merge_attempted").is_empty());
    assert!(c.events("acceptance_gate").is_empty());
    assert!(c.events("merge_auto_requested").is_empty());

    // The set time has passed since the lift: makibad asks for the head.
    c.conn()
        .execute(
            "UPDATE events SET occurred_at = ?1 WHERE kind = 'merge_hold_lifted'",
            [LONG_AGO],
        )
        .unwrap();
    c.passes_until(&mut m, |c| !c.events("merge_auto_requested").is_empty());
    c.more_passes(&mut m, 3);

    assert_eq!(
        c.makibad_requests(),
        ["accepted"],
        "{:?}",
        c.merge_requests()
    );
    let attempts = c.events("merge_attempted");
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0]["head"], json!(h));
    assert_eq!(c.auto_notices().len(), 1, "{:?}", c.auto_notices());
}
