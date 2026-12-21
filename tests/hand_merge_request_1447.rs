//! Issue 1447: a request that the person merge a pull request by hand is its own entry, closed by
//! the merge: a pending entry of kind `merge`, `escalated`, whose context holds `hand`.
//!
//! - The merge gate makes one when only the person's own merge on GitHub passes its refusal, at a
//!   head whose CI and diff review passed: no declared test, an edited existing test outside a
//!   range, a protected path changed. In a range it takes the place of the line `gate` question.
//!   A refusal makiba can deal with stays a question, and an edit the person approved lands.
//! - The secretary makes one with the `merge` tool's action `hand`, which also holds the head.
//! - It has no yes or no: `answer`, `merge approve` and `merge refuse` are refused.
//! - The merge answers it; another head, a close of the pull request, the gate allowing the head
//!   and an abandoned run withdraw it.
//! - `makiba screen model` lists it in `hand_merges`, and in neither `answers` nor `merges`.
//!
//! The world is that of `tests/web_ui_refusals_do_not_pause.rs` (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone in the repositories folder, the door in this process,
//! a stand-in for `gh` answering from the case's folder), copied here, with the PR watch's pass of
//! `tests/pr_hand_merge.rs`. The mode is `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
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
const OLD: &str = "def test_old():\n    assert 1 + 1 == 2\n";
const OLD_EDITED: &str = "def test_old():\n    assert 1 + 2 == 3\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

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

/// What a pull request of a case holds.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A test commit and its fix: the gate lets it land.
    Plain,
    /// A test commit, and a fix that also edits `tests/test_old.py`, there before the test commit.
    TestsEdited,
    /// No test commit: a new test and the fix in one commit.
    NoManifest,
    /// A test commit, and a fix that also changes a protected path.
    Protected,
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

    /// Task `task` (of the range when `ranged`) with PR `pr` holding `kind`, on a branch of its
    /// own from the base, at a head whose CI passed and, when `reviewed`, whose diff review did.
    fn pr(&self, task: &str, pr: i64, kind: Kind, ranged: bool, reviewed: bool) -> String {
        self.git(&["checkout", "-q", "-B", &format!("b{pr}"), &self.base]);
        let test = || {
            self.commit(
                &format!("test: failing test{TRAILER}"),
                &[("tests/test_calc.py", TEST)],
            )
        };
        match kind {
            Kind::Plain => {
                test();
                self.commit("fix", &[("calc.py", FIXED)]);
            }
            Kind::TestsEdited => {
                test();
                self.commit(
                    "fix",
                    &[("calc.py", FIXED), ("tests/test_old.py", OLD_EDITED)],
                );
            }
            Kind::NoManifest => {
                self.commit(
                    "fix with its test",
                    &[("calc.py", FIXED), ("tests/test_calc.py", TEST)],
                );
            }
            Kind::Protected => {
                test();
                self.commit(
                    "fix",
                    &[
                        ("calc.py", FIXED),
                        ("pyproject.toml", "[project]\nname = 'y'\n"),
                    ],
                );
            }
        }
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

    /// A `gate` query, which asks and sends nothing.
    fn gate_allows(&self, pr: i64, head: &str) {
        let v = self
            .call(
                &self.person,
                "gate",
                json!({"repo": self.repo, "pr": pr, "head": head}),
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"));
        assert_eq!(v["allow"], json!(true), "{v}");
    }

    /// The secretary's `merge hand`.
    fn hand(&self, pr: i64, reason: &str) -> Result<Value, DoorError> {
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "hand", "repo": self.repo, "pr": pr, "reason": reason}),
        )
    }

    /// The person's yes to a design stop of `task` that names `tests` in `edits_tests`.
    fn approve_edits(&self, task: &str, tests: &[&str]) {
        let question = format!(
            "Is the design of {task} approved? It edits the existing tests {}.",
            tests.join(", ")
        );
        let id = self.secretary(
            "pending",
            json!({"action": "add", "task": task, "question": question,
                   "background": "b", "if_yes": "y", "if_no": "n", "recommend": "Yes.",
                   "why": "w", "stop_kind": "design", "recommend_answer": "yes",
                   "edits_tests": tests}),
        )["id"]
            .clone();
        self.secretary("pending", json!({"action": "escalate", "id": id}));
        self.call(&self.person, "answer", json!({"id": id, "answer": "yes"}))
            .unwrap_or_else(|e| panic!("answer: {e:?}"));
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

    /// Every hand-merge request, whatever its status, oldest first.
    fn hands(&self) -> Vec<Entry> {
        self.entries()
            .into_iter()
            .filter(|e| e.context["hand"] == true)
            .collect()
    }

    /// The one hand-merge request there is, waiting for the person, of `pr` at `head` for `cause`.
    fn one(&self, pr: i64, head: &str, cause: &str) -> Entry {
        let all = self.hands();
        assert_eq!(all.len(), 1, "{:#?}", self.entries());
        let e = all[0].clone();
        assert_eq!(
            (e.kind.as_str(), e.status.as_str()),
            ("merge", "escalated"),
            "{e:?}"
        );
        let c = &e.context;
        assert_eq!(c["repo"], json!(self.repo), "{e:?}");
        assert_eq!(c["pr"], json!(pr), "{e:?}");
        assert_eq!(c["head"], json!(head), "{e:?}");
        assert_eq!(c["cause"], json!(cause), "{e:?}");
        for part in ["if_yes", "if_no", "recommend", "recommend_answer"] {
            assert!(c.get(part).is_none(), "{part}: {e:?}");
        }
        assert!(
            e.question.contains(&format!("{}#{pr}", self.repo))
                && e.question
                    .ends_with(&format!("https://github.com/{}/pull/{pr}", self.repo))
                && e.question.lines().count() == 1,
            "{e:?}"
        );
        e
    }

    fn entry(&self, id: i64) -> Entry {
        self.entries().into_iter().find(|e| e.id == id).unwrap()
    }

    fn waiting(&self) -> Vec<i64> {
        self.hands()
            .iter()
            .filter(|e| e.status == "escalated")
            .map(|e| e.id)
            .collect()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut st = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// The PR watch's pass until an event of `kind` is there (a time cap only as a hang watchdog).
    fn watch_until(&self, kind: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let mut watch = PrWatch::from_env();
        let until = Instant::now() + Duration::from_secs(60);
        while self.events(kind).is_empty() {
            assert!(Instant::now() < until, "no {kind} was recorded");
            watch.pass(&w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn model(&self, lang: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        // 2030-01-01: after every time of the case.
        screen::model(&status, 1_893_456_000_000, &Words::new(lang))
    }
}

fn denied(r: Result<Value, DoorError>, id: i64, what: &str) {
    let e = r.expect_err("a hand-merge request has no answer");
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    assert!(
        e.message.contains(&format!(
            "pending entry {id} asks you to merge {what} yourself on GitHub; it has no answer"
        )),
        "{e:?}"
    );
}

#[test]
fn a_range_refusal_for_no_declared_test_asks_for_the_merge_and_no_yes_or_no() {
    let c = Case::new("hand-range");
    let head = c.pr("t1", 7, Kind::NoManifest, true, true);
    c.refused(7, &head, "no_manifest");
    let e = c.one(7, &head, "no_test");
    assert_eq!(e.context["range_id"], json!(c.range), "{e:?}");
    assert_eq!(c.entries().len(), 1, "no question: {:#?}", c.entries());
    let stops = c.events("belt_stopped");
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!(stops[0]["line"], json!("gate"));
    assert_eq!(stops[0]["pending_id"], json!(e.id));

    // The same refusal again is the same entry, and a read of GitHub that fails later asks nothing.
    c.refused(7, &head, "no_manifest");
    assert_eq!(c.one(7, &head, "no_test").id, e.id);
    std::fs::write(c.gh.join("fail.view"), "").unwrap();
    c.refused(7, &head, "unavailable");
    assert_eq!(c.one(7, &head, "no_test").id, e.id);
    assert_eq!(c.entries().len(), 1, "{:#?}", c.entries());
    assert_eq!(c.events("belt_stopped").len(), 1);
}

#[test]
fn a_refusal_outside_a_range_asks_for_the_merge() {
    let c = Case::new("hand-alone");
    let head = c.pr("t1", 7, Kind::NoManifest, false, true);
    c.refused(7, &head, "no_manifest");
    c.one(7, &head, "no_test");
    assert_eq!(c.entries().len(), 1, "{:#?}", c.entries());
}

#[test]
fn makibads_own_request_of_an_edited_test_outside_a_range_asks_for_the_merge() {
    let c = Case::new("hand-edited");
    let head = c.pr("t1", 7, Kind::TestsEdited, false, true);
    let ready = c.append(
        "queue_readiness",
        json!({"repo": c.repo, "pr": 7, "head_oid": head, "task_id": "t1",
               "base": "main", "base_tip": c.base, "ci_base": c.base,
               "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
               "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
    );
    let auto = json!({"task": "t1", "readiness": ready, "since": T1, "after_ms": 0,
                      "waited_ms": 0});
    let v = c
        .door
        .merge_by_makibad(&c.repo, 7, &head, auto)
        .unwrap_or_else(|e| panic!("makibad's request: {e:?}"));
    assert_eq!(v["verdict"], json!("tests_edited"), "{v}");
    c.one(7, &head, "tests_edited");
}

#[test]
fn a_protected_path_changed_asks_for_the_merge() {
    let c = Case::new("hand-protected");
    let head = c.pr("t1", 7, Kind::Protected, true, true);
    c.refused(7, &head, "rejected");
    c.one(7, &head, "protected_path");
    assert_eq!(c.entries().len(), 1, "{:#?}", c.entries());
}

#[test]
fn what_makiba_can_deal_with_stays_a_question_or_lands() {
    let c = Case::new("hand-not");
    // Its diff review left the head unread: another review round passes it.
    let h7 = c.pr("t1", 7, Kind::Plain, true, false);
    let unread = json!({"verdict": "not-established", "kind": "diff", "reader": "codex",
                        "round": 1, "allowed": 3, "head": h7, "reason": "cut"});
    c.conn()
        .execute(
            "INSERT INTO commands (actor, verb, status, result_json)
             VALUES (?1, 'review', 'done', ?2)",
            rusqlite::params![
                makiba::spec::worker_agent_id("t1"),
                json!({"result": unread}).to_string()
            ],
        )
        .unwrap();
    c.refused(7, &h7, "review_missing");
    // No declared test and no review: not yet a head to merge.
    let h8 = c.pr("t2", 8, Kind::NoManifest, true, false);
    c.refused(8, &h8, "no_manifest");
    // Edited tests of a range task: a yes lands them.
    let h9 = c.pr("t3", 9, Kind::TestsEdited, true, true);
    c.refused(9, &h9, "tests_edited");
    assert_eq!(c.hands(), vec![], "{:#?}", c.entries());
    let lines: Vec<(String, Value)> = c
        .entries()
        .into_iter()
        .filter(|e| e.context["stop_line"] != "pause")
        .map(|e| (e.kind, e.context["stop_line"].clone()))
        .collect();
    let q = |line: &str| ("question".to_string(), json!(line));
    assert_eq!(lines, vec![q("gate"), q("gate"), q("tests")]);

    // A test edit the person approved at design lands through makibad.
    let d = Case::new("hand-approved");
    let head = d.pr("t1", 7, Kind::TestsEdited, true, true);
    d.approve_edits("t1", &["tests/test_old.py"]);
    let v = d.request(7, &head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(d.hands(), vec![], "{:#?}", d.entries());
}

#[test]
fn it_has_no_answer_and_the_persons_pass_still_lands_it_once() {
    let c = Case::new("hand-answer");
    let head = c.pr("t1", 7, Kind::NoManifest, true, true);
    c.refused(7, &head, "no_manifest");
    let e = c.one(7, &head, "no_test");
    let what = format!("{}#7", c.repo);
    for answer in ["yes", "no"] {
        denied(
            c.call(&c.person, "answer", json!({"id": e.id, "answer": answer})),
            e.id,
            &what,
        );
    }
    for action in ["approve", "refuse"] {
        denied(
            c.call(
                &c.person,
                "merge",
                json!({"action": action, "id": e.id, "shown": "x"}),
            ),
            e.id,
            &what,
        );
    }
    let told = makiba::status_local::merge_entry_text(&c.db, e.id)
        .unwrap_err()
        .to_string();
    assert!(told.contains("yourself on GitHub"), "{told}");
    assert_eq!(c.entry(e.id), e, "nothing was answered");

    let sum = e.context["pass"]["case_sum"].clone();
    assert!(sum.is_string(), "{e:?}");
    c.call(&c.person, "pass", json!({"id": e.id, "shown": sum}))
        .unwrap_or_else(|e| panic!("pass: {e:?}"));
    assert_eq!(c.entry(e.id).answer.as_deref(), Some("passed"));
    let v = c.request(7, &head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.events("merge_attempted").len(), 1);
    assert_eq!(c.hands().len(), 1, "{:#?}", c.hands());
}

#[test]
fn the_secretary_asks_for_a_merge_by_hand_and_the_head_is_held() {
    let c = Case::new("hand-told");
    let head = c.pr("t1", 7, Kind::Plain, false, true);
    let v = c.hand(7, "It changes the runbook's program.").unwrap();
    let e = c.one(7, &head, "told");
    assert_eq!(v["pending_id"], json!(e.id), "{v}");
    assert!(
        e.question.contains("It changes the runbook's program."),
        "{e:?}"
    );
    let held = c.events("merge_held");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["head"], json!(head));

    // The same again is the same entry and the same hold.
    let v = c.hand(7, "It changes the runbook's program.").unwrap();
    assert_eq!(v["pending_id"], json!(e.id), "{v}");
    assert_eq!(c.events("merge_held").len(), 1);
    c.one(7, &head, "told");

    let usage = c.hand(7, " ").unwrap_err();
    assert_eq!(usage.kind, ErrorKind::Usage, "{usage:?}");
    let unknown = c.hand(99, "x").unwrap_err();
    assert_eq!(unknown.kind, ErrorKind::Conflict, "{unknown:?}");

    // An act of makibad that awaits its landing.
    let d = Case::new("hand-awaits");
    let head = d.pr("t1", 7, Kind::Plain, false, true);
    let v = d.request(7, &head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let acting = d.hand(7, "x").unwrap_err();
    assert_eq!(acting.kind, ErrorKind::Conflict, "{acting:?}");
    assert_eq!(d.hands(), vec![]);
}

#[test]
fn the_merge_closes_it() {
    let c = Case::new("hand-merged");
    let head = c.pr("t1", 7, Kind::NoManifest, true, true);
    c.refused(7, &head, "no_manifest");
    let e = c.one(7, &head, "no_test");
    c.view(7, &head, "MERGED");
    c.watch_until("pr_merged");
    let now = c.entry(e.id);
    assert_eq!(now.status, "answered", "{now:?}");
    assert_eq!(now.answer.as_deref(), Some("merged"));
    assert_eq!(now.answered_by.as_deref(), Some("makibad"));
}

#[test]
fn a_close_of_the_pull_request_withdraws_it() {
    let c = Case::new("hand-closed");
    let head = c.pr("t1", 7, Kind::NoManifest, false, true);
    c.refused(7, &head, "no_manifest");
    let e = c.one(7, &head, "no_test");
    c.view(7, &head, "CLOSED");
    c.watch_until("pr_closed");
    assert_eq!(c.entry(e.id).status, "withdrawn");
}

#[test]
fn a_new_head_withdraws_it_and_a_refusal_there_makes_another() {
    for (name, ranged) in [("hand-head-range", true), ("hand-head", false)] {
        let c = Case::new(name);
        let first = c.pr("t1", 7, Kind::NoManifest, ranged, true);
        c.refused(7, &first, "no_manifest");
        let e = c.one(7, &first, "no_test");
        c.commit("more", &[("more.py", "x = 1\n")]);
        let second = c.record("t1", 7, "pushed", true);
        assert_ne!(first, second);
        let gone = c.entry(e.id);
        assert_eq!(gone.status, "withdrawn", "{gone:?}");
        assert_eq!(gone.context["withdrawn_by"], json!("makibad"));
        assert_eq!(c.waiting(), Vec::<i64>::new());
        c.refused(7, &second, "no_manifest");
        let all = c.hands();
        assert_eq!(all.len(), 2, "{all:#?}");
        assert_eq!(all[1].status, "escalated");
        assert_eq!(all[1].context["head"], json!(second));
    }
}

#[test]
fn the_gate_allowing_the_head_withdraws_it() {
    // In a range and outside one: the secretary's request for a head the gate lets through.
    for (name, ranged) in [("hand-allow-range", true), ("hand-allow", false)] {
        let c = Case::new(name);
        let head = c.pr("t1", 7, Kind::Plain, ranged, true);
        c.hand(7, "x").unwrap();
        let e = c.one(7, &head, "told");
        c.gate_allows(7, &head);
        assert_eq!(c.entry(e.id).status, "withdrawn");
    }
    // The gate's own, once the person approved the edit.
    let c = Case::new("hand-allow-edit");
    let head = c.pr("t1", 7, Kind::TestsEdited, false, true);
    c.refused(7, &head, "tests_edited");
    let e = c.one(7, &head, "tests_edited");
    c.approve_edits("t1", &["tests/test_old.py"]);
    c.gate_allows(7, &head);
    assert_eq!(c.entry(e.id).status, "withdrawn");
}

#[test]
fn an_abandoned_run_withdraws_it() {
    let c = Case::new("hand-abandon");
    let head = c.pr("t1", 7, Kind::NoManifest, false, true);
    c.refused(7, &head, "no_manifest");
    let e = c.one(7, &head, "no_test");
    c.call(
        &c.person,
        "close",
        json!({"task_id": "t1", "abandon": true, "reason": "r"}),
    )
    .unwrap_or_else(|e| panic!("close: {e:?}"));
    assert_eq!(c.entry(e.id).status, "withdrawn");
}

#[test]
fn makibad_makes_none_again_at_a_head_whose_request_the_secretary_withdrew() {
    let c = Case::new("hand-withdrawn");
    let head = c.pr("t1", 7, Kind::NoManifest, true, true);
    c.refused(7, &head, "no_manifest");
    let e = c.one(7, &head, "no_test");
    c.secretary("merge", json!({"action": "withdraw", "id": e.id}));
    assert_eq!(c.entry(e.id).status, "withdrawn");
    c.refused(7, &head, "no_manifest");
    assert_eq!(c.hands().len(), 1, "{:#?}", c.hands());
    assert_eq!(c.entries().len(), 1, "nor a question: {:#?}", c.entries());

    // After makibad's own withdrawal (the pull request moved and came back) it makes one again.
    c.commit("more", &[("more.py", "x = 1\n")]);
    let second = c.record("t1", 7, "pushed", true);
    c.refused(7, &second, "no_manifest");
    c.git(&["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(c.record("t1", 7, "pushed", true), head);
    assert_eq!(c.waiting(), Vec::<i64>::new());
    c.git(&["reset", "-q", "--hard", &second]);
    c.record("t1", 7, "pushed", true);
    c.refused(7, &second, "no_manifest");
    let all = c.hands();
    assert_eq!(all.len(), 3, "{all:#?}");
    assert_eq!(c.waiting(), vec![all[2].id]);
}

#[test]
fn the_screen_model_lists_it_on_its_own() {
    let c = Case::new("hand-model");
    assert!(c.model("en").get("hand_merges").is_none());
    let h7 = c.pr("t1", 7, Kind::NoManifest, true, true);
    let h8 = c.pr("t2", 8, Kind::Plain, false, true);
    c.refused(7, &h7, "no_manifest");
    c.hand(8, "The runbook says so.").unwrap();
    c.append(
        "pr_read",
        json!({"repo": c.repo, "pr": 7, "title": "Add a thing"}),
    );
    let ids = c.waiting();
    assert_eq!(ids.len(), 2, "{:#?}", c.entries());

    let english = "It declares no acceptance test, so makiba cannot land it.";
    for lang in ["en", "ja"] {
        let words = Words::new(lang);
        let reason = words.get("hand.no_test");
        assert_eq!(reason == english, lang == "en", "{reason}");
        let m = c.model(lang);
        let rows = m["hand_merges"].as_array().expect("hand_merges").clone();
        assert_eq!(rows.len(), 2, "{rows:#?}");
        let r = &rows[0];
        assert_eq!(r["id"], json!(ids[0]));
        assert_eq!(r["task_id"], json!("t1"));
        assert_eq!(r["project"], json!(c.name));
        assert_eq!(r["repo"], json!(c.repo));
        assert_eq!(r["pr"], json!(7));
        assert_eq!(r["title"], json!("Add a thing"));
        assert_eq!(r["head"], json!(h7));
        assert_eq!(
            r["link"],
            json!(format!("https://github.com/{}/pull/7", c.repo))
        );
        assert_eq!(r["cause"], json!("no_test"));
        assert_eq!(r["reason"], json!(reason));
        assert!(r["age_s"].is_i64(), "{r}");
        assert_eq!(r["row"]["title"], json!("Add a thing"));
        assert_eq!(r["row"]["state"], json!("needs_you"));
        assert!(
            r["row"]["detail"]
                .as_str()
                .unwrap()
                .contains(&words.get("hand.title")),
            "{r}"
        );
        for none in ["lines", "approve"] {
            assert!(r.get(none).is_none(), "{r}");
        }
        let r = &rows[1];
        assert_eq!(r["id"], json!(ids[1]));
        assert_eq!(r["pr"], json!(8));
        assert_eq!(r["head"], json!(h8));
        assert_eq!(r["cause"], json!("told"));
        assert_eq!(r["reason"], json!("The runbook says so."));
        assert_eq!(m["answers"]["entries"], json!([]));
        assert_eq!(m["merges"], json!([]));
        assert_eq!(m["top"]["needs_you"], json!(2));
    }

    for id in ids {
        c.secretary("merge", json!({"action": "withdraw", "id": id}));
    }
    assert!(c.model("en").get("hand_merges").is_none());
}

#[test]
fn a_manual_merge_closes_it_when_no_run_follows_the_pull_request() {
    // Issue 1847: the run completed outside a range more than a day ago, so no run follows its
    // pull request; the request for the merge still waits for the person.
    let c = Case::new("hand-merged-unfollowed");
    let head = c.pr("t1", 7, Kind::NoManifest, false, true);
    c.refused(7, &head, "no_manifest");
    let e = c.one(7, &head, "no_test");
    c.conn()
        .execute(
            "UPDATE runs SET status = 'completed',
               completed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','-3 days')
             WHERE task_id = 't1'",
            [],
        )
        .unwrap();
    assert_eq!(c.waiting(), vec![e.id]);
    c.view(7, &head, "MERGED");
    c.watch_until("pr_merged");
    let now = c.entry(e.id);
    assert_eq!(now.status, "answered", "{now:?}");
    assert_eq!(now.answer.as_deref(), Some("merged"));
    assert_eq!(now.answered_by.as_deref(), Some("makibad"));
}
