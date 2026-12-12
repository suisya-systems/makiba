//! Issue 1447: the secretary's `merge hand` over makibad's own request of a head takes the gate's
//! case off it: the person's `makiba pass` never passes a case the entry's text no longer names.
//!
//! The world is that of `tests/hand_merge_request_1447.rs`, copied here.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const OLD: &str = "def test_old():\n    assert 1 + 1 == 2\n";

/// The stand-in for the GitHub CLI. The case's folder is named by the repository in the arguments
/// (`--repo [github.com/]o/<name>` or `repos/o/<name>/...`). `pr view <n>` prints `view.<n>`; the
/// check runs and workflow runs of a commit print `<sha>.check-runs` / `<sha>.runs`. A file
/// `fail.view` makes every `pr view` fail.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a##*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if [ -e "$dir/fail.view" ]; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
  cat "$dir/view.$3"; exit 0
fi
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "10");
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "50");
            std::env::set_var("MAKIBA_LANDING_RETRY_MS", "0");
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

/// One pending entry.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    id: i64,
    kind: String,
    status: String,
    question: String,
    answer: Option<String>,
    answered_by: Option<String>,
    context: Value,
}

/// One repository's world: an origin, the project's clone, `state.db`, the door, and a range of
/// this project approved under `acceptance`.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    base: String,
    range: i64,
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
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1, 2]', 2, 5, 'h',
                         'secretary', 'active', 'acceptance', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [name],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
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
            range,
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", BUGGY),
                ("tests/test_old.py", OLD),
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
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, text).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door.handle(Some(key), verb, args, None, false)
    }

    /// `call` by the secretary, which must succeed.
    fn secretary(&self, verb: &str, args: Value) -> Value {
        self.call(&self.secretary, verb, args)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    /// Task `task` (of the range when `ranged`) with PR `pr`, which has no test commit, on a branch of its
    /// own from the base, at a head whose CI passed and, when `reviewed`, whose diff review did.
    fn pr(&self, task: &str, pr: i64, ranged: bool, reviewed: bool) -> String {
        self.git(&["checkout", "-q", "-B", &format!("b{pr}"), &self.base]);
        self.commit(
            "fix with its test",
            &[("calc.py", FIXED), ("tests/test_calc.py", TEST)],
        );
        {
            let w = StateWriter::open(&self.db).unwrap();
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: &self.name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
            let run: i64 = w
                .conn()
                .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                    r.get(0)
                })
                .unwrap();
            if ranged {
                w.conn()
                    .execute(
                        "UPDATE runs SET range_id = ?1 WHERE id = ?2",
                        [self.range, run],
                    )
                    .unwrap();
            }
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                     VALUES (?1, ?2, 'code', 'fake', 'b', '/nonexistent', 'verified')",
                    rusqlite::params![run, format!("{task}-s1")],
                )
                .unwrap();
        }
        self.record(task, pr, "opened", reviewed)
    }

    /// The branch's head is the head of PR `pr` of `task`: published, its CI passed (every commit
    /// before it failed), recorded as `state`, and reviewed when asked.
    fn record(&self, task: &str, pr: i64, state: &str, reviewed: bool) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        self.view(pr, &head, "OPEN");
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer(
                sha,
                "check-runs",
                json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                       "completed_at": T1, "suite": 1}),
            );
            self.answer(
                sha,
                "runs",
                json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
            );
            self.append(
                "ci_completed",
                json!({"repo": self.repo, "pr": pr, "head_oid": sha,
                       "status": if ok { "passed" } else { "failed" },
                       "fail_count": 0, "pending_count": 0, "total_checks": 1,
                       "probe_attempts": 1}),
            );
        }
        if state == "opened" {
            // As the PR watch takes it: the tool's check before CI refuses some of these heads.
            let w = StateWriter::open(&self.db).unwrap();
            prwatch::register(&w, "pr_opened", task, &self.repo, pr, &head).unwrap();
        } else {
            self.secretary(
                "pr",
                json!({"state": state, "repo": self.repo, "pr": pr, "head": head, "task": task}),
            );
        }
        if reviewed {
            let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                                "allowed": 3, "head": head,
                                "findings": {"blocker": 0, "major": 0, "minor": 0}});
            self.conn()
                .execute(
                    "INSERT INTO commands (actor, verb, status, result_json)
                     VALUES (?1, 'review', 'done', ?2)",
                    rusqlite::params![
                        makiba::spec::worker_agent_id(task),
                        json!({"result": answer}).to_string()
                    ],
                )
                .unwrap();
        }
        head
    }

    /// What GitHub answers for PR `pr`, at `head` in `state`.
    fn view(&self, pr: i64, head: &str, state: &str) {
        let merged = state == "MERGED";
        let view = json!({
            "number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
            "baseRefName": "main", "headRefOid": head,
            "headRefName": format!("makiba/t{}", pr - 6), "state": state, "title": "Add a thing",
            "mergedAt": if merged { json!(T1) } else { Value::Null },
            "mergedBy": if merged { json!({"login": "owner"}) } else { Value::Null },
            "mergeCommit": if merged { json!({"oid": self.base}) } else { Value::Null },
        });
        let tmp = self.gh.join(format!("view.{pr}.tmp"));
        std::fs::write(&tmp, view.to_string()).unwrap();
        std::fs::rename(&tmp, self.gh.join(format!("view.{pr}"))).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, line: Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    fn append(&self, kind: &str, payload: Value) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap()
    }

    /// Issue 2021: the PR watch's `queue_readiness` `ready` of `head` of PR `pr`, which a merge
    /// request at that head needs.
    fn told_ready(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": pr, "head_oid": head,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
    }

    /// The secretary's `merge` request for PR `pr` at `head`: the gate's answer.
    fn request(&self, pr: i64, head: &str) -> Value {
        self.told_ready(pr, head);
        self.secretary(
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": pr, "head": head}),
        )
    }

    /// `request`, refused with `verdict`.
    fn refused(&self, pr: i64, head: &str, verdict: &str) {
        let v = self.request(pr, head);
        assert_eq!(v["allow"], json!(false), "{v}");
        assert_eq!(v["verdict"], json!(verdict), "{v}");
    }

    /// The secretary's `merge hand`.
    fn hand(&self, pr: i64, reason: &str) -> Result<Value, DoorError> {
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "hand", "repo": self.repo, "pr": pr, "reason": reason}),
        )
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.db).unwrap();
        c.busy_timeout(Duration::from_secs(30)).unwrap();
        c
    }

    /// Every pending entry, oldest first.
    fn entries(&self) -> Vec<Entry> {
        let c = self.conn();
        let mut st = c
            .prepare(
                "SELECT id, kind, status, question, answer, answered_by, context_json
                 FROM pending ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| {
            Ok(Entry {
                id: r.get(0)?,
                kind: r.get(1)?,
                status: r.get(2)?,
                question: r.get(3)?,
                answer: r.get(4)?,
                answered_by: r.get(5)?,
                context: serde_json::from_str(&r.get::<_, String>(6)?).unwrap(),
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn entry(&self, id: i64) -> Entry {
        self.entries().into_iter().find(|e| e.id == id).unwrap()
    }
}

#[test]
fn a_request_the_secretary_rewrote_no_longer_passes_the_gates_case() {
    let c = Case::new("hand-rewritten");
    let head = c.pr("t1", 7, true, true);
    c.refused(7, &head, "no_manifest");
    let all = c.entries();
    assert_eq!(all.len(), 1, "{all:#?}");
    let own = &all[0];
    assert_eq!(own.context["cause"], json!("no_test"), "{own:?}");
    let sum = own.context["pass"]["case_sum"].clone();
    assert!(sum.is_string() && own.context["key"].is_string(), "{own:?}");

    let v = c.hand(7, "It changes the runbook.").unwrap();
    assert_eq!(v["pending_id"], json!(own.id), "{v}");
    let told = c.entry(own.id);
    assert!(
        told.question.contains("It changes the runbook."),
        "{told:?}"
    );
    assert_eq!(told.context["cause"], json!("told"), "{told:?}");
    for key in ["pass", "key"] {
        assert!(told.context.get(key).is_none(), "{key}: {told:?}");
    }

    let e = c
        .call(&c.person, "pass", json!({"id": own.id, "shown": sum}))
        .expect_err("the case is not what the entry asks any more");
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    assert_eq!(c.entry(own.id), told, "nothing was answered");

    // The gate still refuses, and gives the entry its own text and case again. Issue 1976: the
    // hand's hold refuses every merge request, so it is lifted first.
    c.secretary("merge", json!({"action": "lift", "repo": c.repo, "pr": 7}));
    c.refused(7, &head, "no_manifest");
    let again = c.entry(own.id);
    assert_eq!(again.question, own.question);
    assert_eq!(again.context["pass"], own.context["pass"], "{again:?}");
    c.call(&c.person, "pass", json!({"id": own.id, "shown": sum}))
        .unwrap_or_else(|e| panic!("pass: {e:?}"));
}
