//! Issue 1867: makibad asks for no merge of a pull request while a push of its branch waits for
//! the order of skills and roles (Issue 1845), which would land the old head without the commits
//! that wait. It asks once that push has ended. The push still counts once it has resumed and not
//! yet gone, and one of another run of the same branch counts too. A task with no waiting push is
//! asked for as before.
//!
//! The harness is `tests/auto_merge_update.rs`'s: a local origin publishes `refs/pull/<n>/head`,
//! the project's clone sits in the repositories folder, and `gh` is a stand-in script. No makibad
//! loop runs, the test calls `AutoMerge::pass` itself, and a waiting push is written as push.rs
//! records one: an `accepted` command and its `push_waits`. Every case runs under
//! `merge_approval_mode` `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::door::{Door, issue_key};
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

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for `gh`, as `tests/merge_act.rs`'s: each call is written to `calls`.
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
    project: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    base: String,
    /// The pull request's head.
    head: String,
}

impl Case {
    /// PR 7 of task `t1` at head H: the test commit failed CI, H passed it, the worker's last diff
    /// review passed at H, and the run is open, so the gate allows H under `acceptance`. No
    /// readiness record yet.
    fn unready(name: &str) -> Case {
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
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
            project: name.to_string(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", BUGGY),
                ("pyproject.toml", "[project]\nname = 'x'\n"),
                (".github/workflows/ci.yml", "on: push\n"),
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
            &[("tests/test_calc.py", TEST)],
        );
        c.commit("fix", &[("calc.py", FIXED)]);
        c.head = c.ci_all(7);
        c.reviewed(7, &c.head);
        c.read(&c.head);
        c
    }

    /// `unready`, and the PR watch told H ready for the queue.
    fn new(name: &str) -> Case {
        let c = Case::unready(name);
        c.append(
            "t1",
            "queue_readiness",
            json!({"repo": c.repo, "pr": 7, "head_oid": c.head, "task_id": "t1",
                   "base": "main", "base_tip": c.base, "ci_base": c.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// An event of `task`'s run written as makibad writes it, outside the door.
    fn append(&self, task: &str, kind: &str, payload: Value) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap()
    }

    /// A `ci_completed` row.
    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.append(
            "t1",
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
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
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

    /// The code task `t1` has a passed diff review of `head`, and a watch ties it to PR `pr` at
    /// `head`.
    fn reviewed(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        let t = |sql: &str, p: &[&dyn rusqlite::ToSql]| w.conn().execute(sql, p).unwrap();
        t(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
            &[&run],
        );
        t(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status)
             VALUES (?1, ?2, ?3, ?4, 'completed')",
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

    /// The GraphQL read of PR 7: open at `head`, on a branch with no merge queue.
    fn read(&self, head: &str) {
        let v = json!({"data": {"repository": {"pullRequest": {
            "id": "PR_x", "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": Value::Null,
            "mergeCommit": Value::Null, "mergedAt": Value::Null,
        }}}});
        std::fs::write(self.gh.join("read.json"), v.to_string()).unwrap();
    }

    /// Another run of the project, on `branch`.
    fn other_run(&self, task: &str, branch: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &self.project,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET branch = ?2 WHERE task_id = ?1",
                [task, branch],
            )
            .unwrap();
    }

    /// A `push` of `task` is accepted. Its id.
    fn push_started(&self, task: &str) -> i64 {
        let db = self.conn();
        db.execute(
            "INSERT INTO commands (actor, verb, status, args_json)
             VALUES ('makibad', 'push', 'accepted', ?1)",
            [json!({"task": task}).to_string()],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    /// A `push` of `task` that waits for the order. Its id.
    fn push_waiting(&self, task: &str) -> i64 {
        let id = self.push_started(task);
        self.append(
            task,
            "push_waits",
            json!({"task_id": task, "command": id, "head": self.head}),
        );
        id
    }

    /// The wait of the push `id` of `task` is over, and the push runs.
    fn push_resumes(&self, task: &str, id: i64) {
        self.append(
            task,
            "push_resumes",
            json!({"task_id": task, "command": id}),
        );
    }

    /// The push `id` has gone.
    fn push_ended(&self, id: i64) {
        self.conn()
            .execute("UPDATE commands SET status = 'done' WHERE id = ?1", [id])
            .unwrap();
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

    /// The statuses of makibad's `merge` commands, oldest first.
    fn makibad_requests(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT status FROM commands WHERE verb = 'merge' AND actor = 'makibad'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Five passes, none of which starts a request. A pass drops a finished request only at the
    /// start of the next pass, so a request a pass started is still in flight right after it.
    fn assert_not_asked(&self, m: &mut AutoMerge, why: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        for i in 0..5 {
            m.pass(&w).unwrap();
            assert_eq!(m.in_flight(), 0, "pass {i} started a request: {why}");
        }
        assert!(self.makibad_requests().is_empty());
        assert!(self.events("merge_attempted").is_empty());
        assert!(self.events("merge_auto_requested").is_empty());
    }

    /// Passes of `m` until its requests in flight are over and `done` holds (at most 30 s, a hang
    /// watchdog only).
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

    /// makibad asked for H once and the gate allowed it.
    fn assert_asked_once(&self, m: &mut AutoMerge) {
        self.passes_until(m, |c| !c.events("merge_auto_requested").is_empty());
        for _ in 0..3 {
            self.passes_until(m, |_| true);
        }
        assert_eq!(self.makibad_requests(), ["accepted"]);
        let attempts = self.events("merge_attempted");
        assert_eq!(attempts.len(), 1, "{attempts:?}");
        assert_eq!(attempts[0]["head"], json!(self.head));
    }

    fn pass_of(&self) -> AutoMerge {
        AutoMerge::new(Arc::clone(&self.door), Duration::ZERO)
    }
}

#[test]
fn no_request_while_a_push_waits_and_one_follows_once_it_has_gone() {
    let c = Case::new("waits");
    let push = c.push_waiting("t1");
    let mut m = c.pass_of();
    c.assert_not_asked(&mut m, "a push of t1 waits");

    // Released, and not yet at origin: the old head is still not asked for.
    c.push_resumes("t1", push);
    c.assert_not_asked(&mut m, "the push of t1 runs after its wait");

    c.push_ended(push);
    c.assert_asked_once(&mut m);
}

#[test]
fn a_waiting_push_of_another_run_of_the_branch_holds_the_request_too() {
    let c = Case::new("same-branch");
    c.other_run("t2", "makiba/t1");
    let push = c.push_waiting("t2");
    let mut m = c.pass_of();
    c.assert_not_asked(&mut m, "a push of the branch of t1 waits");

    c.push_ended(push);
    c.assert_asked_once(&mut m);
}

#[test]
fn a_task_with_no_waiting_push_is_asked_for_as_before() {
    let c = Case::new("no-wait");
    // A push of t1 that never waited, and a waiting push of another branch.
    c.push_started("t1");
    c.other_run("t2", "makiba/t2");
    c.push_waiting("t2");
    c.assert_asked_once(&mut c.pass_of());
}

#[test]
fn a_head_that_failed_acceptance_alone_waits_for_the_push_too() {
    let c = Case::unready("acceptance");
    c.append(
        "t1",
        "acceptance_approvable",
        json!({"repo": c.repo, "pr": 7, "head_oid": c.head}),
    );
    let push = c.push_waiting("t1");
    let mut m = c.pass_of();
    c.assert_not_asked(&mut m, "a push of t1 waits");

    c.push_ended(push);
    let w = StateWriter::open(&c.db).unwrap();
    m.pass(&w).unwrap();
    assert_eq!(m.in_flight(), 1, "no request once the push has gone");
    c.passes_until(&mut m, |_| true);
}

#[test]
fn a_request_started_before_the_push_waited_records_nothing() {
    let c = Case::new("door");
    let push = c.push_waiting("t1");
    // makibad's request, made as the pass makes it.
    let auto = json!({"task": "t1", "readiness": Value::Null, "since": T1,
                      "after_ms": 0, "waited_ms": 0});
    let err = c
        .door
        .merge_by_makibad(&c.repo, 7, &c.head, auto)
        .expect_err("makibad's request while a push waits is refused");
    let text = format!("{err:?}");
    assert!(
        text.contains("no longer waits for a merge request"),
        "{text}"
    );
    assert!(c.makibad_requests().iter().all(|s| s != "accepted"));
    assert!(c.events("merge_attempted").is_empty());

    c.push_ended(push);
    c.assert_asked_once(&mut c.pass_of());
}
