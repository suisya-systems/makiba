//! Issue 2021: the merge verb refuses a head that readiness never said can be queued (stop line 8).
//!
//! A `merge` request that is neither makibad's own nor made with the person's key is refused while
//! the newest `queue_readiness` at the requested head is not `ready`, before the gate (nothing
//! judged or sent) and again in the final transaction, before any other exit there. Stop line 8's
//! exceptions pass: a head readiness could not judge (`unknown`) with the secretary's finding
//! (`found_ready`), the no-checks request (the newest CI watch result is `ci_watch_failed`
//! `no_checks:` at the head), and a head whose request makibad made on the by-construction path
//! (`auto.approvable`). A refusal is recorded with `merge_request_unready` and does not count as
//! the head's request, so makibad asks for the head once it is ready.
//!
//! The harness is `tests/hold_refuses_merge_1976.rs`'s: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder, and `gh` is a
//! stand-in script (`MAKIBA_GH`) that answers from files of the case's folder. The door is called
//! in process; no makibad loop runs, the test calls `AutoMerge::pass` itself. While `hook` is in
//! the case's folder, the stand-in's `pr view 7` (a gate run, with the door's lock released) first
//! runs this binary's helper mode, which appends the hook's events once. Every case runs under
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
const OTHER: &str = "dddddddddddddddddddddddddddddddddddddddd";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The words of this rule's refusal.
const UNREADY: &str = "has no queue-readiness record that says it can be queued";

/// Names the hook file in the helper mode's environment.
const HELPER: &str = "MERGE_UNREADY_HELPER";

/// The stand-in for `gh`, as `tests/hold_refuses_merge_1976.rs`'s, with the hook of `pr view 7`.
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
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if [ "$3" = 7 ] && [ -e "$dir/hook" ]; then
    MERGE_UNREADY_HELPER="$dir/hook" "$MERGE_UNREADY_SELF" helper_mode_appends_the_hooks_events --exact --test-threads=1 >> "$dir/helper.log" 2>&1
  fi
  cat "$dir/view.$3"; exit 0
fi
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
            std::env::set_var("MERGE_UNREADY_SELF", std::env::current_exe().unwrap());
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
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
    /// PR 7's head: CI passed, reviewed; no readiness recorded yet.
    head: String,
}

impl Case {
    /// Task `t1`, in use; PR 7 of `t1` passed CI and its review, and readiness has not judged it.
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
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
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
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content.unwrap()).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Publish `head` as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish_at(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head,
                          "headRefName": "makiba/t1"});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// An event of task `t1` written as makibad writes it, outside the door.
    fn append(&self, kind: &str, payload: Value) -> i64 {
        append_to(&self.db, kind, &payload)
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
            self.append(
                "ci_completed",
                json!({"repo": self.repo, "pr": pr, "head_oid": sha,
                       "status": if ok { "passed" } else { "failed" },
                       "fail_count": 0, "pending_count": 0, "total_checks": 1,
                       "probe_attempts": 1}),
            );
        }
        head
    }

    /// The code task `t1` has a passed diff review of `head`, and a watch ties it to PR `pr`.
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

    /// The GraphQL read of PR 7: open at `head`, on a branch with no merge queue.
    fn read(&self, head: &str) {
        let v = json!({"data": {"repository": {"pullRequest": {
            "id": "PR_x", "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": Value::Null,
            "mergeCommit": Value::Null, "mergedAt": Value::Null,
        }}}});
        std::fs::write(self.gh.join("read.json"), v.to_string()).unwrap();
    }

    /// A `queue_readiness` of `head` with `verdict`, as the PR watch writes it; its event id.
    fn readiness(&self, head: &str, verdict: &str) -> i64 {
        self.append("queue_readiness", self.readiness_payload(head, verdict))
    }

    fn readiness_payload(&self, head: &str, verdict: &str) -> Value {
        let reason = if verdict == "ready" {
            Value::Null
        } else {
            json!("merge state UNKNOWN")
        };
        json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "t1",
               "base": "main", "base_tip": self.base, "ci_base": self.base,
               "merge_state": "clean", "verdict": verdict, "reason": reason,
               "own_checks": [], "landings": [], "watched": false, "command": Value::Null})
    }

    /// The watch of `head` ended with no result, for a reason that says it has no checks.
    fn no_checks(&self, head: &str) {
        self.append(
            "ci_watch_failed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head,
                   "reason": "no_checks: the head has no check runs and no statuses"}),
        );
    }

    /// makibad's own request of `head` on the by-construction path, as the door records it.
    fn makibad_by_construction(&self, actor: &str, head: &str) {
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
                 VALUES (?1, 'merge', ?2, 'rejected', ?3, '2026-01-01T00:00:00.000Z')",
                [
                    actor.to_string(),
                    json!({"action": "request", "repo": self.repo, "pr": 7, "head": head,
                           "method": "squash",
                           "auto": {"task": "t1", "readiness": Value::Null, "since": T1,
                                    "approvable": 41, "after_ms": 0, "waited_ms": 0}})
                    .to_string(),
                    json!({"result": {"status": "refused", "verdict": "review_missing"}})
                        .to_string(),
                ],
            )
            .unwrap();
    }

    /// While the next gate runs (the lock released), the events `events` are appended once.
    fn during_gate(&self, events: Vec<(&str, Value)>) {
        let events: Vec<Value> = events
            .into_iter()
            .map(|(k, p)| json!({"kind": k, "payload": p}))
            .collect();
        let hook = json!({"db": self.db, "events": events});
        std::fs::write(self.gh.join("hook"), hook.to_string()).unwrap();
    }

    /// The door's answer to the secretary's `merge` request of PR 7 at `head`, with `extra`.
    fn request_at(&self, head: &str, extra: Value) -> Result<Value, DoorError> {
        let mut args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": head});
        if let Value::Object(m) = extra {
            for (k, v) in m {
                args[k] = v;
            }
        }
        self.door
            .handle(Some(&self.secretary), "merge", args, None, true)
    }

    fn request(&self) -> Result<Value, DoorError> {
        self.request_at(&self.head, json!({}))
    }

    /// The person's own `merge` request of PR 7 at its head.
    fn person_request(&self) -> Result<Value, DoorError> {
        self.door.handle(
            Some(&self.person),
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head}),
            None,
            false,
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

    /// `(id, actor, status)` of every `merge` request command, oldest first.
    fn merge_requests(&self) -> Vec<(i64, String, String)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT id, actor, status FROM commands WHERE verb = 'merge'
                 AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The gate's calls of the stand-in so far (`pr view 7`).
    fn gate_reads(&self) -> usize {
        std::fs::read_to_string(self.gh.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("pr view 7"))
            .count()
    }

    /// The next passes start makibad's own request of the head, and it is accepted.
    fn makibad_asks(&self, m: &mut AutoMerge, when: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        assert_eq!(
            m.in_flight(),
            1,
            "{when}: makibad started no request: {:?}",
            self.merge_requests()
        );
        // A hang watchdog only: the pass reports the request's end itself.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            if m.in_flight() == 0 && !self.events("merge_auto_requested").is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "{when}: not done within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mine: Vec<_> = self
            .merge_requests()
            .into_iter()
            .filter(|(_, a, _)| a == "makibad")
            .collect();
        assert_eq!(mine.len(), 1, "{when}: {:?}", self.merge_requests());
        assert_eq!(mine[0].2, "accepted", "{when}: {:?}", self.merge_requests());
    }
}

fn append_to(db: &Path, kind: &str, payload: &Value) -> i64 {
    let w = StateWriter::open(db).unwrap();
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(payload),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap()
}

fn no_time(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), Duration::ZERO)
}

/// This rule's refusal: a conflict in its words, which says nothing was judged or sent.
fn unready(r: Result<Value, DoorError>, when: &str) -> DoorError {
    let e = match r {
        Ok(v) => panic!("{when}: a head never told ready was taken: {v}"),
        Err(e) => e,
    };
    assert_eq!(e.kind, ErrorKind::Conflict, "{when}: {e:?}");
    assert!(e.message.contains(UNREADY), "{when}: {e:?}");
    assert!(
        e.message.contains("nothing was judged or sent"),
        "{when}: {e:?}"
    );
    e
}

/// The request reached the gate and was not refused by this rule; the gate's answer.
fn judged(c: &Case, before: usize, r: Result<Value, DoorError>, when: &str) -> Value {
    let v = match r {
        Ok(v) => v,
        Err(e) => {
            assert!(
                !e.message.contains(UNREADY),
                "{when}: refused unready: {e:?}"
            );
            panic!("{when}: {e:?}");
        }
    };
    assert!(c.gate_reads() > before, "{when}: the gate did not run: {v}");
    v
}

/// Helper mode, run by the stand-in during a gate: append the hook's events once, then remove it.
#[test]
fn helper_mode_appends_the_hooks_events() {
    let Ok(path) = std::env::var(HELPER) else {
        return;
    };
    let h: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let db = PathBuf::from(h["db"].as_str().unwrap());
    for e in h["events"].as_array().unwrap() {
        append_to(&db, e["kind"].as_str().unwrap(), &e["payload"]);
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_head_with_no_readiness_record_is_refused_to_the_secretary_and_asked_for_once_ready() {
    let c = Case::new("none");
    let mut m = no_time(&c);
    let e = unready(c.request(), "no readiness record");
    assert!(
        e.message.contains(&c.head[..7]),
        "the refusal names the head: {e:?}"
    );
    assert_eq!(c.gate_reads(), 0, "nothing is judged");
    assert!(c.events("acceptance_gate").is_empty(), "no gate row");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
    let refused = c.merge_requests();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].2, "rejected", "{refused:?}");
    let seen = c.events("merge_request_unready");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["command_id"], json!(refused[0].0), "{seen:?}");
    assert_eq!(seen[0]["head"], json!(c.head), "{seen:?}");

    // The refusal is not the head's request: makibad asks once the head is told ready.
    c.readiness(&c.head, "ready");
    c.makibad_asks(&mut m, "after the refusal, told ready");
    assert_eq!(c.events("merge_attempted").len(), 1);
}

#[test]
fn the_persons_own_request_at_an_unready_head_passes_as_today() {
    let c = Case::new("person");
    let v = judged(&c, 0, c.person_request(), "the person's request");
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert!(c.events("merge_request_unready").is_empty());
}

#[test]
fn a_ready_record_of_another_head_does_not_let_the_head_through() {
    let c = Case::new("older");
    c.readiness(OTHER, "ready");
    unready(c.request(), "ready only at another head");
    assert_eq!(c.gate_reads(), 0, "nothing is judged");
}

#[test]
fn a_head_told_ready_is_judged_and_lands() {
    let c = Case::new("ready");
    c.readiness(&c.head, "ready");
    let v = judged(&c, 0, c.request(), "told ready");
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert!(c.events("merge_request_unready").is_empty());
}

#[test]
fn a_head_readiness_could_not_judge_passes_only_with_the_secretarys_finding() {
    let c = Case::new("unknown");
    let id = c.readiness(&c.head, "unknown");
    let e = unready(c.request(), "unknown, no finding");
    assert!(
        e.message
            .contains(&format!("queue_readiness {id}: unknown")),
        "the refusal names the record: {e:?}"
    );
    assert!(e.hint.contains("found_ready"), "{e:?}");
    assert_eq!(c.gate_reads(), 0);

    let found =
        json!({"found_ready": "CI passed, no conflict, no landing of tools/ since its base"});
    let v = judged(
        &c,
        0,
        c.request_at(&c.head, found),
        "unknown, with the finding",
    );
    assert_eq!(v["status"], json!("accepted"), "{v}");
}

#[test]
fn a_finding_does_not_pass_a_head_with_no_readiness_record() {
    let c = Case::new("finding-none");
    let found = json!({"found_ready": "looks ready to me"});
    unready(c.request_at(&c.head, found), "a finding, no record");
    assert_eq!(c.gate_reads(), 0);
}

#[test]
fn the_no_checks_request_passes_at_its_head_only() {
    let c = Case::new("no-checks");
    c.no_checks(OTHER);
    unready(c.request(), "no checks at another head");
    assert_eq!(c.gate_reads(), 0);

    c.no_checks(&c.head);
    judged(&c, 0, c.request(), "no checks at the head");
    assert!(
        c.events("merge_request_unready").len() == 1,
        "only the first refusal"
    );
}

#[test]
fn a_head_makibad_asked_for_by_construction_passes() {
    let c = Case::new("construction");
    c.makibad_by_construction("makibad", OTHER);
    c.makibad_by_construction("secretary", &c.head);
    unready(
        c.request(),
        "makibad's request at another head, or the secretary's",
    );
    assert_eq!(c.gate_reads(), 0);

    c.makibad_by_construction("makibad", &c.head);
    judged(
        &c,
        0,
        c.request(),
        "makibad's by-construction request at the head",
    );
}

#[test]
fn readiness_lost_while_the_gate_ran_is_refused_in_the_final_transaction() {
    let c = Case::new("race");
    let mut m = no_time(&c);
    c.readiness(&c.head, "ready");
    c.during_gate(vec![(
        "queue_readiness",
        c.readiness_payload(&c.head, "unknown"),
    )]);
    unready(c.request(), "unknown recorded while the gate ran");
    assert_eq!(c.gate_reads(), 1, "the gate ran once");
    assert!(
        !c.gh.join("hook").exists(),
        "the hook ran: {}",
        std::fs::read_to_string(c.gh.join("helper.log")).unwrap_or_default()
    );
    assert!(
        c.events("acceptance_gate").is_empty(),
        "the gate row is rolled back"
    );
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
    let refused = c.merge_requests();
    assert_eq!(refused.len(), 1, "{refused:?}");
    let seen = c.events("merge_request_unready");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["command_id"], json!(refused[0].0), "{seen:?}");

    c.readiness(&c.head, "ready");
    c.makibad_asks(&mut m, "told ready again");
}

#[test]
fn readiness_lost_while_the_gate_ran_is_refused_before_the_required_checks_exit() {
    let c = Case::new("race-checks");
    let mut m = no_time(&c);
    c.readiness(&c.head, "ready");
    c.during_gate(vec![
        (
            "config_set",
            json!({"project": c.name, "key": "required_checks", "value": "test"}),
        ),
        (
            "required_checks_read",
            json!({"project": c.name, "repo": c.repo, "branch": "main", "ok": true,
                   "read": []}),
        ),
        ("queue_readiness", c.readiness_payload(&c.head, "unknown")),
    ]);
    unready(
        c.request(),
        "unknown and checks missing, recorded while the gate ran",
    );
    assert_eq!(c.gate_reads(), 1, "the gate ran once");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
    let refused = c.merge_requests();
    assert_eq!(refused.len(), 1, "{refused:?}");
    let seen = c.events("merge_request_unready");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["command_id"], json!(refused[0].0), "{seen:?}");

    // Told ready again, with the required checks back: makibad asks.
    c.append(
        "required_checks_read",
        json!({"project": c.name, "repo": c.repo, "branch": "main", "ok": true,
               "read": ["test"]}),
    );
    c.readiness(&c.head, "ready");
    c.makibad_asks(&mut m, "told ready again");
}
