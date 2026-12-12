//! Issue 2042: a merge request refused because the head's readiness is `update` or `hold` is not
//! the head's request, so makibad asks for the merge itself once the head is told ready.
//!
//! The merge verb's check refuses a request while the newest `queue_readiness` of the run's newest
//! head says `update` or `hold`, before the gate (nothing judged or sent). Such a refusal of a
//! request that is not makibad's own (the secretary's, or the person's) is recorded with a
//! `merge_request_unready` naming its command, as Issue 2021 records its own refusals; makibad's
//! `requested` and `again_due` then leave the command out.
//!
//! The harness is `tests/merge_unready_2021.rs`'s, trimmed: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder, and `gh` is a
//! stand-in script (`MAKIBA_GH`) that answers from files of the case's folder. The door is called
//! in process; no makibad loop runs, the test calls `AutoMerge::pass` itself. Every case runs under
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

/// The words of the merge check's readiness refusal.
const NOT_READY: &str = "is not ready for the queue (makibad's queue_readiness";

/// The stand-in for `gh`, as `tests/merge_unready_2021.rs`'s without its gate hook.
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

    /// A `queue_readiness` of the head with `verdict` (and `reason` when not ready), as the PR
    /// watch writes it; its event id.
    fn readiness(&self, verdict: &str, reason: Option<&str>) -> i64 {
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": self.head, "task_id": "t1",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": verdict, "reason": reason,
                   "own_checks": [], "landings": [], "watched": false,
                   "command": Value::Null}),
        )
    }

    /// The door's answer to a `merge` request of PR 7 at its head with the key `key`.
    fn request_with(&self, key: &str, via_mcp: bool) -> Result<Value, DoorError> {
        self.door.handle(
            Some(key),
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head}),
            None,
            via_mcp,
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

    /// The next passes start makibad's own request of the head, once, and it is accepted.
    fn makibad_asks_once(&self, m: &mut AutoMerge, when: &str) {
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
        // Another pass asks nothing more of the head.
        m.pass(&w).unwrap();
        assert_eq!(m.in_flight(), 0, "{when}: makibad asked again");
        let mine: Vec<_> = self
            .merge_requests()
            .into_iter()
            .filter(|(_, a, _)| a == "makibad")
            .collect();
        assert_eq!(mine.len(), 1, "{when}: {:?}", self.merge_requests());
        assert_eq!(mine[0].2, "accepted", "{when}: {:?}", self.merge_requests());
    }

    /// A request refused by the merge check for the readiness record `readiness`, before the
    /// gate, and recorded so that it is not the head's request.
    fn refused_not_ready(&self, r: Result<Value, DoorError>, readiness: i64, verdict: &str) {
        let e = match r {
            Ok(v) => panic!("{verdict}: a head not ready for the queue was taken: {v}"),
            Err(e) => e,
        };
        assert_eq!(e.kind, ErrorKind::Conflict, "{verdict}: {e:?}");
        assert!(e.message.contains(NOT_READY), "{verdict}: {e:?}");
        assert!(
            e.message.contains(&format!("queue_readiness {readiness}:")),
            "{verdict}: the refusal names the record: {e:?}"
        );
        assert!(
            e.message.contains("nothing was judged or sent"),
            "{verdict}: {e:?}"
        );
        assert_eq!(self.gate_reads(), 0, "{verdict}: nothing is judged");
        assert!(self.events("acceptance_gate").is_empty(), "{verdict}");
        assert!(self.events("merge_attempted").is_empty(), "{verdict}");
        let refused = self.merge_requests();
        assert_eq!(refused.len(), 1, "{verdict}: {refused:?}");
        assert_eq!(refused[0].2, "rejected", "{verdict}: {refused:?}");
        let seen = self.events("merge_request_unready");
        assert_eq!(seen.len(), 1, "{verdict}: {seen:?}");
        assert_eq!(seen[0]["command_id"], json!(refused[0].0), "{seen:?}");
        assert_eq!(seen[0]["head"], json!(self.head), "{seen:?}");
        assert_eq!(seen[0]["readiness"], json!(readiness), "{seen:?}");
        assert_eq!(seen[0]["verdict"], json!(verdict), "{seen:?}");
    }
}

fn no_time(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), Duration::ZERO)
}

#[test]
fn a_secretary_request_refused_for_an_update_is_asked_for_once_ready() {
    let c = Case::new("update");
    let mut m = no_time(&c);
    let id = c.readiness("update", Some("behind"));
    c.refused_not_ready(c.request_with(&c.secretary, true), id, "update");

    // The refusal is not the head's request: makibad asks once the head is told ready.
    c.readiness("ready", None);
    c.makibad_asks_once(&mut m, "after the update refusal, told ready");
    assert_eq!(c.events("merge_attempted").len(), 1);
}

#[test]
fn a_secretary_request_refused_for_a_hold_readiness_is_asked_for_once_ready() {
    let c = Case::new("hold");
    let mut m = no_time(&c);
    let id = c.readiness("hold", Some("conflicts with #8"));
    c.refused_not_ready(c.request_with(&c.secretary, true), id, "hold");

    c.readiness("ready", None);
    c.makibad_asks_once(&mut m, "after the hold refusal, told ready");
    assert_eq!(c.events("merge_attempted").len(), 1);
}

#[test]
fn the_persons_request_refused_for_an_update_is_asked_for_once_ready() {
    let c = Case::new("person");
    let mut m = no_time(&c);
    let id = c.readiness("update", Some("behind"));
    c.refused_not_ready(c.request_with(&c.person, false), id, "update");

    c.readiness("ready", None);
    c.makibad_asks_once(&mut m, "after the person's refused request, told ready");
    assert_eq!(c.events("merge_attempted").len(), 1);
}
