//! Issue 1556 (docs/design/auto-merge.md): makibad asks for the merge of a ready head at once,
//! and a hold that is to keep a pull request waiting stays until it is lifted.
//!
//! With `MAKIBA_AUTO_MERGE_AFTER_MS` unset, the first pass that sees a ready head asks for it.
//! A `merge` hold can name the task before any pull request is recorded, and it stands across new
//! heads, a close and a reopen, until a `lift`, a landing or the run's close. A `merge_held`
//! recorded before this (no `keep` in its payload) keeps its old rule: it ends at the next head;
//! holding again over it records a hold that stays.
//!
//! The harness is `tests/auto_merge.rs`'s: a local origin publishes `refs/pull/<n>/head`, the
//! project's clone sits in the repositories folder, and `gh` is a stand-in script (`MAKIBA_GH`)
//! that answers from files of the case's folder. The door is called in process; no makibad loop
//! runs, the test calls `AutoMerge::pass` itself. A pass decides synchronously whether it starts a
//! request (`AutoMerge::in_flight`), so no case waits for a time to pass. Every case runs under
//! `merge_approval_mode` `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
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

/// The stand-in for `gh`, as `tests/auto_merge.rs`'s.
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
    /// Task `t1`, in use, with no pull request yet.
    fn bare(name: &str) -> Case {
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
        c
    }

    /// As `bare`, then PR 7 recorded and ready.
    fn new(name: &str) -> Case {
        let mut c = Case::bare(name);
        c.publish();
        c
    }

    /// PR 7 of task `t1` at head H: the test commit failed CI, H passed it, the worker's last diff
    /// review passed at H, so the gate allows H under `acceptance`; the PR watch told H ready.
    fn publish(&mut self) {
        let c = self;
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

    /// A second head of PR 7, passed, reviewed, recorded (`fix_pushed`) and told ready.
    fn new_head(&mut self) {
        self.commit(
            "more",
            &[("calc.py", Some(FIXED)), ("more.py", Some("x = 1\n"))],
        );
        let head = self.ci_all(7);
        self.append(
            "fix_pushed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "t1"}),
        );
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "UPDATE commands SET result_json = json_set(result_json, '$.result.head', ?1)
                 WHERE verb = 'review'",
                [&head],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 SELECT ?1, 7, ?2, id FROM runs WHERE task_id = 't1'",
                [&self.repo, &head],
            )
            .unwrap();
        self.read(&head);
        self.ready(&head);
        self.head = head;
    }

    /// `merge` `action` of the task, by the secretary.
    fn by_task(&self, action: &str) -> Value {
        self.tool(
            "merge",
            json!({"action": action, "task": "t1", "reason": "the owner tries it first"}),
        )
        .unwrap_or_else(|e| panic!("{action} by task: {e:?}"))
    }

    /// `merge` `action` of PR 7, by the secretary.
    fn by_pr(&self, action: &str) -> Result<Value, DoorError> {
        self.tool(
            "merge",
            json!({"action": action, "repo": self.repo, "pr": 7, "reason": "another lands first"}),
        )
    }

    /// A `merge_held` of the head as the door wrote it before Issue 1556.
    fn old_hold(&self) -> i64 {
        self.append(
            "merge_held",
            json!({"repo": self.repo, "pr": 7, "head": self.head, "task_id": "t1",
                   "reason": "recorded before", "by": "secretary"}),
        )
    }

    /// One pass starts no request, and none is recorded.
    fn asks_nothing(&self, m: &mut AutoMerge, when: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        assert_eq!(m.in_flight(), 0, "{when}: a request was started");
        assert!(
            self.makibad_requests().is_empty(),
            "{when}: {:?}",
            self.merge_requests()
        );
    }

    /// The next pass starts the request of the head, and the gate allows it.
    fn asks_at_once(&self, m: &mut AutoMerge, when: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        assert_eq!(m.in_flight(), 1, "{when}: no request was started");
        self.passes_until(m, |c| !c.events("merge_auto_requested").is_empty());
        assert_eq!(
            self.makibad_requests(),
            ["accepted"],
            "{when}: {:?}",
            self.merge_requests()
        );
        let attempts = self.events("merge_attempted");
        assert_eq!(attempts.len(), 1, "{when}: {attempts:?}");
        assert_eq!(attempts[0]["head"], json!(self.head), "{when}");
    }
}

/// The pass as makibad makes it, with the variable unset.
fn as_makibad(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), auto_merge::after_from_env())
}

/// The pass with no set time, so that a case on holds does not hang on the default.
fn no_time(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), Duration::ZERO)
}

#[test]
fn a_ready_head_is_asked_for_in_the_pass_that_sees_it() {
    let c = Case::new("at-once");
    c.asks_at_once(&mut as_makibad(&c), "a ready head");
}

#[test]
fn a_hold_of_the_task_made_before_the_pull_request_stays_until_it_is_lifted() {
    let mut c = Case::bare("by-task");
    let v = c.by_task("hold");
    assert_eq!(v["status"], json!("held"), "{v}");
    assert_eq!(v["task"], json!("t1"), "{v}");
    assert_eq!(c.by_task("hold")["hold"], v["hold"], "the same hold again");

    c.publish();
    let mut m = as_makibad(&c);
    c.asks_nothing(&mut m, "held before the pull request");
    c.new_head();
    c.asks_nothing(&mut m, "held at a later head");

    let lifted = c.by_task("lift");
    assert_eq!(lifted["status"], json!("lifted"), "{lifted}");
    assert_eq!(lifted["hold"], v["hold"], "{lifted}");
    c.asks_at_once(&mut m, "after the lift");
}

#[test]
fn a_hold_by_task_names_one_open_task_and_nothing_else() {
    let c = Case::new("refused");
    let both = c.tool(
        "merge",
        json!({"action": "hold", "task": "t1", "repo": c.repo, "pr": 7, "reason": "r"}),
    );
    assert_eq!(both.unwrap_err().kind, ErrorKind::Usage);
    let unknown = c.tool(
        "merge",
        json!({"action": "hold", "task": "none", "reason": "r"}),
    );
    assert_eq!(unknown.unwrap_err().kind, ErrorKind::NotFound);
    c.conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = 't1'",
            [],
        )
        .unwrap();
    let closed = c.tool(
        "merge",
        json!({"action": "hold", "task": "t1", "reason": "r"}),
    );
    assert_eq!(closed.unwrap_err().kind, ErrorKind::Conflict);
    assert!(c.events("merge_held").is_empty());
}

#[test]
fn a_hold_of_the_pull_request_stays_at_a_new_head_and_over_a_close() {
    let mut c = Case::new("by-pr");
    let v = c.by_pr("hold").unwrap_or_else(|e| panic!("hold: {e:?}"));
    c.new_head();
    let mut m = no_time(&c);
    c.asks_nothing(&mut m, "held, then a new head");
    for kind in ["pr_closed", "pr_reopened"] {
        c.append(kind, json!({"repo": c.repo, "pr": 7, "task_id": "t1"}));
    }
    let again = c.by_pr("hold").unwrap_or_else(|e| panic!("hold: {e:?}"));
    assert_eq!(again["hold"], v["hold"], "the same hold still stands");
    c.asks_nothing(&mut m, "after a close and a reopen");
    c.append("run_closed", json!({"status": "completed"}));
    assert_eq!(c.by_pr("lift").unwrap_err().kind, ErrorKind::NotFound);
}

#[test]
fn an_old_hold_still_ends_at_the_next_head() {
    let mut c = Case::new("old");
    c.old_hold();
    c.asks_nothing(&mut no_time(&c), "the old hold at its head");
    c.new_head();
    c.asks_at_once(&mut no_time(&c), "the old hold ended");
}

#[test]
fn holding_again_over_an_old_hold_records_one_that_stays() {
    for action in ["hold", "hand"] {
        let mut c = Case::new(&format!("renewed-{action}"));
        let old = c.old_hold();
        let v = c
            .by_pr(action)
            .unwrap_or_else(|e| panic!("{action}: {e:?}"));
        assert_ne!(v["hold"], json!(old), "{action}: {v}");
        assert_eq!(c.events("merge_held").len(), 2, "{action}");
        c.new_head();
        c.asks_nothing(&mut no_time(&c), action);
    }
}
