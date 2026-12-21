//! Issue 2078: a landing that would break another open task's declared test is named before it
//! lands.
//!
//! When a pull request's head starts waiting for a merge request (told ready for the queue),
//! makibad runs the declared tests of the project's other open runs on the tree that landing would
//! make (`crosscheck`), records `crosscheck_ended`, and names each task it would break to the
//! secretary. Only makibad's own merge request waits for the check; the secretary's request is
//! answered with the check's state.
//!
//! The world is `tests/auto_merge_push_waits_1867.rs`'s: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder, and `gh` is a
//! stand-in script. Pull request 7 of task `p` makes the door (`door.py`) refuse a done report
//! without `lessons`; it is told ready. Task `c1`'s pull request 11 has a test commit whose declared
//! test sends a done report with text only, and a fix. The base names an acceptance check
//! (`.github/acceptance-check`), and the checker runs through a stand-in boundary
//! (`MAKIBA_ACCEPTANCE_BOUNDARY`) that drops bubblewrap's arguments; it holds a run while the case's
//! state folder has `hold`, fails to start while it has `broken`, and leaves a descendant holding
//! its output in a session of its own while it has `linger`. Declared tests are Python (skipped
//! where pytest is missing). No makibad loop runs: the test calls `Crosscheck::pass` and
//! `AutoMerge::pass` itself, and waits on records. Every case runs under `merge_approval_mode`
//! `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::crosscheck::{self, Crosscheck};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::Places;
use makiba::daemon::prwatch;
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
/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

/// The base's door: a done report needs text.
const DOOR: &str = "def accepts(report):\n    return \"text\" in report\n";
/// Pull request 7's door: a done report needs text and lessons.
const DOOR_LESSONS: &str =
    "def accepts(report):\n    return \"text\" in report and \"lessons\" in report\n";
/// Pull request 7's declared test.
const TEST_P: &str = "from door import accepts\n\n\ndef test_lessons_needed():\n    \
                      assert not accepts({\"text\": \"x\"})\n";
/// Task c1's declared test: it sends a done report with text only, under the base's rules.
const TEST_C1: &str = "import rules\nfrom door import accepts\nfrom c1 import report\n\n\n\
                       def test_report():\n    assert rules.OK\n    assert accepts(report())\n";
/// The base's rules, which c1's test reads.
const RULES: &str = "OK = True\n";
/// Task c1's fix.
const FIX_C1: &str = "def report():\n    return {\"text\": \"done\"}\n";

/// The stand-in for `gh`, as `tests/auto_merge_push_waits_1867.rs`'s; while the case's folder
/// holds `wait`, a call first writes `reached` and waits for `wait` to go (as
/// `tests/auto_merge_race.rs`'s).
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

/// The stand-in boundary. It runs in the checker's scratch clone, `<state>/tmp/<scratch>/repo`.
const BOUNDARY: &str = r#"#!/bin/sh
state=$(cd "$PWD/../../.." && pwd)
echo "$PWD" >> "$state/runs"
if [ -e "$state/linger" ]; then
  # A session of its own: setsid where the system has the program (macOS has none), else perl's.
  if command -v setsid >/dev/null 2>&1; then new_session="setsid"
  else new_session="/usr/bin/perl -e 'use POSIX (); POSIX::setsid(); exec @ARGV or die' --"; fi
  eval "$new_session sh -c 'echo \$\$ > \"\$1/linger.pid\"; exec sleep 60' sh \"\$state\" &"
fi
if [ -e "$state/hold" ]; then
  echo $$ > "$state/held"
  while [ -e "$state/hold" ]; do sleep 0.05; done
fi
if [ -e "$state/broken" ]; then echo "bwrap: setting up uid map: Permission denied" >&2; exit 1; fi
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-ins' folder and the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        let boundary = home.path().join("boundary");
        common::exe::write(&boundary, BOUNDARY);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var("MAKIBA_ACCEPTANCE_BOUNDARY", &boundary);
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// Whether the checker can judge a Python test here (as `tests/push_acceptance_local_2001.rs`).
fn pytest_here() -> bool {
    let here = Command::new("python3")
        .args(["-c", "import _pytest.config.findpaths"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !here {
        eprintln!("skipped: pytest is not installed here");
    }
    here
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

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "not within {WAIT:?}: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One project's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    tmp: tempfile::TempDir,
    project: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    state: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    base: String,
    /// Pull request 7's head.
    head: String,
}

impl Case {
    /// Pull request 7 of task `p` at head H changes the door so that a report needs `lessons`;
    /// its test commit failed CI, H passed it, its diff review passed at H, and it is told ready.
    /// Task `c1`'s pull request 11 has its test commit and a fix.
    fn new(name: &str) -> Case {
        Case::with(name, DOOR_LESSONS, true)
    }

    /// As `new`, with pull request 7's door `door`, and c1's fix pushed or not.
    fn with(name: &str, door: &str, c1_fix: bool) -> Case {
        let c = Case::bare(name, door);
        if c1_fix {
            c.candidate("c1", 11, Some(FIX_C1));
        } else {
            c.candidate("c1", 11, None);
        }
        c.ready();
        c
    }

    /// Pull request 7 alone, not told ready, no other run.
    fn bare(name: &str, door: &str) -> Case {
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
            task_id: "p",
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
        let door_ = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            tmp,
            project: name.to_string(),
            repo: format!("o/{name}"),
            origin,
            gh,
            state,
            db,
            door: door_,
            secretary,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("door.py", DOOR),
                ("rules.py", RULES),
                (".github/acceptance-check", "acceptance\n"),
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
            "test: lessons are needed\n\nAcceptance-Test: tests/test_p.py",
            &[("tests/test_p.py", TEST_P)],
        );
        c.commit("The door needs lessons", &[("door.py", door)]);
        c.head = c.ci_all(7);
        c.reviewed(7, &c.head);
        c.read(&c.head);
        c.git(&["checkout", "-q", "main"]);
        c
    }

    /// The PR watch told pull request 7's head ready. The record's id.
    fn ready(&self) -> i64 {
        self.append(
            "p",
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": self.head, "task_id": "p",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        )
    }

    /// Another open run `task` of the project with pull request `pr` from the base: its test
    /// commit declaring `tests/test_<task>.py` (c1's test), and its fix `c1.py` when given. Its
    /// head.
    fn candidate(&self, task: &str, pr: i64, fix: Option<&str>) -> String {
        self.git(&["checkout", "-q", "-b", task, &self.base]);
        let test = format!("tests/test_{task}.py");
        let mut head = self.commit(
            &format!("test: {task}\n\nAcceptance-Test: {test}"),
            &[(&test, &TEST_C1.replace("from c1", &format!("from {task}")))],
        );
        if let Some(fix) = fix {
            head = self.commit("fix", &[(&format!("{task}.py"), fix)]);
        }
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        self.git(&["checkout", "-q", "main"]);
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
                [task, &format!("makiba/{task}")],
            )
            .unwrap();
        prwatch::register(&w, "pr_opened", task, &self.repo, pr, &head).unwrap();
        head
    }

    /// A new head of `task`'s pull request `pr`: a commit with `files` on its branch, recorded as
    /// makibad records a fix. The head.
    fn push_candidate(&self, task: &str, pr: i64, files: &[(&str, &str)]) -> String {
        self.git(&["checkout", "-q", task]);
        let head = self.commit("another fix", files);
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        self.git(&["checkout", "-q", "main"]);
        let w = StateWriter::open(&self.db).unwrap();
        prwatch::register(&w, "fix_pushed", task, &self.repo, pr, &head).unwrap();
        head
    }

    /// Another pull request lands on main with `files` from a run `task` of the project: its
    /// merge at origin, and its `pr_merged` when `recorded`. The merge commit.
    fn land(&self, task: &str, files: &[(&str, &str)], recorded: bool) -> String {
        self.git(&["checkout", "-q", "main"]);
        let merge = self.commit(&format!("landing of {task}"), files);
        if recorded {
            self.record_landing(task, &merge);
        }
        merge
    }

    /// The `pr_merged` of `task`'s run (made completed) with `merge`.
    fn record_landing(&self, task: &str, merge: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &self.project,
            title: Some("T"),
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
        drop(w);
        self.append(
            task,
            "pr_merged",
            json!({"repo": self.repo, "pr": 90, "title": "T", "task_id": task,
                   "merge_commit": merge}),
        );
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

    /// An event of `task`'s run written as makibad writes it, outside the door. Its id.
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

    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.append(
            "p",
            "ci_completed",
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1,
                   "probe_attempts": 1}),
        );
    }

    /// Publish HEAD as PR `pr`: every commit of the PR but its head failed the job `test`, the
    /// head passed it. Its head.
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

    /// Task `p` has a passed diff review of `head`, and a watch ties it to PR `pr` at `head`.
    fn reviewed(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 'p'", [], |r| r.get(0))
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        let t = |sql: &str, p: &[&dyn rusqlite::ToSql]| w.conn().execute(sql, p).unwrap();
        t(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 'p-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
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
                &makiba::spec::worker_agent_id("p"),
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

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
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

    /// The id of the newest event of `kind`, 0 with none.
    fn newest(&self, kind: &str) -> i64 {
        self.conn()
            .query_row(
                "SELECT coalesce(max(id), 0) FROM events WHERE kind = ?1",
                [kind],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// makibad's notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The notices that speak of this check (they name pull request 7's landing).
    fn check_notices(&self) -> Vec<String> {
        let landing = format!("Landing {}#7", self.repo);
        self.notices()
            .into_iter()
            .filter(|n| n.contains(&landing))
            .collect()
    }

    /// makibad's `merge` commands, oldest first.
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

    fn places(&self) -> Places {
        Places {
            workers: self.tmp.path().join("workers"),
            docs: self.tmp.path().join("docs"),
            repos: init().join("repos"),
            settings: self.state.join("settings"),
            state_db: self.db.clone(),
        }
    }

    fn crosscheck(&self) -> Crosscheck {
        Crosscheck::new(self.places()).every(Duration::ZERO)
    }

    /// Passes of `cc` until `n` checks are recorded.
    fn checks(&self, cc: &mut Crosscheck, n: usize) -> Vec<Value> {
        let w = self.writer();
        wait(&format!("{n} crosscheck_ended"), || {
            cc.pass(&w).unwrap();
            self.events("crosscheck_ended").len() >= n
        });
        self.events("crosscheck_ended")
    }

    /// Passes of `cc` until its job's checker is held (the stand-in wrote `held`).
    fn held(&self, cc: &mut Crosscheck) {
        let w = self.writer();
        wait("the checker held", || {
            cc.pass(&w).unwrap();
            self.state.join("held").exists()
        });
    }

    fn hold(&self) {
        std::fs::write(self.state.join("hold"), "").unwrap();
    }

    fn release(&self) {
        let _ = std::fs::remove_file(self.state.join("hold"));
        let _ = std::fs::remove_file(self.state.join("held"));
    }

    fn pending(&self) -> bool {
        crosscheck::pending(&self.conn(), "p", &self.repo, 7, &self.head).unwrap()
    }

    fn auto(&self) -> AutoMerge {
        AutoMerge::new(Arc::clone(&self.door), Duration::ZERO)
    }

    /// Five passes of `m`, none of which starts a request.
    fn assert_not_asked(&self, m: &mut AutoMerge, why: &str) {
        let w = self.writer();
        for i in 0..5 {
            m.pass(&w).unwrap();
            assert_eq!(m.in_flight(), 0, "pass {i} started a request: {why}");
        }
        assert!(self.makibad_requests().is_empty(), "{why}");
        assert!(self.events("merge_auto_requested").is_empty(), "{why}");
    }

    /// Passes of `m` until makibad asked for pull request 7.
    fn assert_asked(&self, m: &mut AutoMerge) {
        let w = self.writer();
        wait("makibad's request", || {
            m.pass(&w).unwrap();
            m.in_flight() == 0 && !self.makibad_requests().is_empty()
        });
    }

    /// The secretary's merge request of pull request 7 at H: its answer.
    fn secretary_requests(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, true)
            .unwrap_or_else(|e| panic!("the secretary's request: {e:?}"))
    }
}

/// The one task of a check named `task`.
fn task_of<'a>(check: &'a Value, task: &str) -> &'a Value {
    check["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == task)
        .unwrap_or_else(|| panic!("{task} is not in {check}"))
}

// ---- 1. the Issue's case ------------------------------------------------------------------

#[test]
fn a_landing_that_would_break_an_open_tasks_declared_test_names_it_first() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-breaks");
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    let t = task_of(&checks[0], "c1");
    assert_eq!(t["outcome"], "breaks", "{}", checks[0]);
    assert_eq!(t["pr"], 11);
    assert_eq!(t["declared"], json!(["tests/test_c1.py"]));
    assert_eq!(checks[0]["pr"], 7);
    assert_eq!(checks[0]["head_oid"], json!(c.head));
    let told = c.check_notices();
    assert_eq!(told.len(), 1, "{told:?}");
    for w in [
        format!("{}#7", c.repo),
        "c1".to_string(),
        format!("{}#11", c.repo),
        "tests/test_c1.py".to_string(),
        "breaks".to_string(),
    ] {
        assert!(
            told[0].contains(&w),
            "the notice does not say {w:?}: {}",
            told[0]
        );
    }
}

// ---- 2. makibad's own request waits for the check -------------------------------------------

#[test]
fn makibad_asks_for_no_merge_until_the_check_has_ended() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-auto-waits");
    c.hold();
    let mut cc = c.crosscheck();
    c.held(&mut cc);
    assert!(c.pending());
    let mut m = c.auto();
    c.assert_not_asked(&mut m, "the check has not ended");
    c.release();
    c.checks(&mut cc, 1);
    assert!(!c.pending());
    c.assert_asked(&mut m);
    let ended = c.newest("crosscheck_ended");
    let asked = c
        .newest("merge_auto_requested")
        .max(c.newest("merge_attempted"));
    assert!(asked == 0 || asked > ended);
}

// ---- 3. the secretary's request is answered with the check's state --------------------------

#[test]
fn a_merge_request_before_the_check_ended_says_so() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-answer");
    c.hold();
    let mut cc = c.crosscheck();
    c.held(&mut cc);
    let answer = c.secretary_requests();
    assert_eq!(answer["crosscheck"]["state"], "not_ended", "{answer}");
    let text = answer["crosscheck"]["text"].as_str().unwrap();
    assert!(text.contains("c1"), "{text}");
    assert!(text.contains(&format!("{}#11", c.repo)), "{text}");
    c.release();
    c.checks(&mut cc, 1);
}

// ---- 4. nothing broken, nothing told --------------------------------------------------------

#[test]
fn a_landing_that_breaks_nothing_tells_nothing() {
    if !pytest_here() {
        return;
    }
    let c = Case::with(
        "cc-passes",
        "def accepts(report):\n    return bool(report.get(\"text\"))\n",
        true,
    );
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    assert_eq!(
        task_of(&checks[0], "c1")["outcome"],
        "passes",
        "{}",
        checks[0]
    );
    assert!(c.check_notices().is_empty(), "{:?}", c.check_notices());
    assert!(!c.pending());
    let mut m = c.auto();
    c.assert_asked(&mut m);
}

// ---- 5. a test already failing on the base --------------------------------------------------

#[test]
fn a_test_already_failing_on_the_base_is_told_apart() {
    if !pytest_here() {
        return;
    }
    let c = Case::bare("cc-without", DOOR_LESSONS);
    c.candidate("c1", 11, Some(FIX_C1));
    // The base already fails c1's test: a landing (not recorded) changed the rules on main.
    c.land("other", &[("rules.py", "OK = False\n")], false);
    c.ready();
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    let t = task_of(&checks[0], "c1");
    assert_eq!(t["outcome"], "fails_without", "{}", checks[0]);
    let told = c.check_notices();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("fails on the base without this landing too"),
        "{}",
        told[0]
    );
}

// ---- 6. a task at its test commit alone -----------------------------------------------------

#[test]
fn a_task_with_only_its_test_commit_is_named_unchecked() {
    if !pytest_here() {
        return;
    }
    let c = Case::with("cc-test-only", DOOR_LESSONS, false);
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    let t = task_of(&checks[0], "c1");
    assert_eq!(t["outcome"], "unchecked", "{}", checks[0]);
    assert!(
        t["why"].as_str().unwrap().contains("only its test commit"),
        "{t}"
    );
    let told = c.check_notices();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("c1") && told[0].contains("not checked"),
        "{}",
        told[0]
    );
    assert!(
        !c.state.join("runs").exists(),
        "the checker ran for a test commit alone"
    );
}

// ---- 7. a run that cannot finish ------------------------------------------------------------

#[test]
fn a_run_that_cannot_finish_is_named_unchecked() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-broken");
    std::fs::write(c.state.join("broken"), "").unwrap();
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    let t = task_of(&checks[0], "c1");
    assert_eq!(t["outcome"], "unchecked", "{}", checks[0]);
    assert!(t["why"].as_str().unwrap().contains("uid map"), "{t}");
    let told = c.check_notices();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("not checked") && told[0].contains("uid map"),
        "{}",
        told[0]
    );
    let mut m = c.auto();
    c.assert_asked(&mut m);
}

// ---- 8. a baseline that cannot be merged ----------------------------------------------------

#[test]
fn a_baseline_that_cannot_be_merged_is_named_unsure() {
    if !pytest_here() {
        return;
    }
    // A landing on main adds a note; pull request 7 merges main and writes c1's note over it; c1
    // adds the same note as pull request 7. So c1's head merges with M1 (both add the same note),
    // but not with the base alone (two different notes added).
    let c = Case::bare("cc-unsure", DOOR_LESSONS);
    let c1_note = "c1's note\n";
    c.land("other", &[("note.txt", "the note of the base\n")], false);
    c.git(&["checkout", "-q", "feature"]);
    c.git(&["merge", "-q", "--no-edit", "main"]);
    let head = c.commit("c1's note", &[("note.txt", c1_note)]);
    c.git(&["update-ref", "refs/pull/7/head", &head]);
    c.git(&["checkout", "-q", "main"]);
    let mut c = c;
    c.head = head.clone();
    {
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", c.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(c.gh.join("view.7"), view.to_string()).unwrap();
        let w = c.writer();
        prwatch::register(&w, "fix_pushed", "p", &c.repo, 7, &head).unwrap();
    }
    c.candidate("c1", 11, Some(FIX_C1));
    c.push_candidate("c1", 11, &[("note.txt", c1_note)]);
    c.ready();
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    let t = task_of(&checks[0], "c1");
    assert_eq!(t["outcome"], "breaks_unsure", "{}", checks[0]);
    assert!(t["why"].as_str().unwrap().contains("conflict"), "{t}");
    assert!(!t["lines"].as_array().unwrap().is_empty(), "{t}");
    assert!(!c.pending());
    let mut m = c.auto();
    c.assert_asked(&mut m);
}

// ---- 9. a landing since the check -----------------------------------------------------------

#[test]
fn a_landing_since_the_check_makes_it_due_again() {
    if !pytest_here() {
        return;
    }
    let c = Case::with(
        "cc-landed-since",
        "def accepts(report):\n    return bool(report.get(\"text\"))\n",
        true,
    );
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    assert_eq!(task_of(&checks[0], "c1")["outcome"], "passes");
    assert!(!c.pending());
    c.land("other", &[("other.txt", "x\n")], true);
    assert!(c.pending(), "a landing since the check leaves it current");
    let checks = c.checks(&mut cc, 2);
    assert_eq!(checks[1]["waits_on"], checks[0]["waits_on"]);
    assert!(checks[1]["landed_through"].as_i64() > checks[0]["landed_through"].as_i64());
    assert!(!c.pending());
}

// ---- 10. a stop while the checker runs ------------------------------------------------------

#[test]
fn a_stop_while_the_checker_runs_ends_it_and_writes_nothing() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-stop");
    c.hold();
    let mut cc = c.crosscheck();
    c.held(&mut cc);
    let pid: i32 = std::fs::read_to_string(c.state.join("held"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let t0 = Instant::now();
    drop(cc);
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    // SAFETY: a signal 0 only asks whether the process is there.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    assert!(!alive, "the held checker {pid} is still running");
    assert!(c.events("crosscheck_ended").is_empty());
    c.release();
}

// ---- 11. a landing while the check runs -----------------------------------------------------

#[test]
fn a_landing_while_the_check_runs_makes_its_result_stale() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-landed-during");
    c.hold();
    let mut cc = c.crosscheck();
    c.held(&mut cc);
    c.land("other", &[("other.txt", "x\n")], true);
    c.release();
    let checks = c.checks(&mut cc, 1);
    let landed = c.newest("pr_merged");
    assert!(
        checks[0]["landed_through"].as_i64().unwrap() < landed,
        "{}",
        checks[0]
    );
    assert!(
        c.pending(),
        "a landing while the check ran leaves it current"
    );
    let checks = c.checks(&mut cc, 2);
    assert_eq!(checks[1]["landed_through"].as_i64(), Some(landed));
    assert!(!c.pending());
}

// ---- 12. a push of a candidate --------------------------------------------------------------

#[test]
fn a_push_of_a_candidate_makes_the_result_stale() {
    if !pytest_here() {
        return;
    }
    // After the check: c1's first fix passes on the merged tree, its second does not.
    let passing = "def report():\n    return {\"text\": \"done\", \"lessons\": \"l\"}\n";
    let c = Case::bare("cc-pushed", DOOR_LESSONS);
    c.candidate("c1", 11, Some(passing));
    c.ready();
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    assert_eq!(
        task_of(&checks[0], "c1")["outcome"],
        "passes",
        "{}",
        checks[0]
    );
    let head = c.push_candidate("c1", 11, &[("c1.py", FIX_C1)]);
    assert!(c.pending(), "a candidate's push leaves the check current");
    let checks = c.checks(&mut cc, 2);
    let t = task_of(&checks[1], "c1");
    assert_eq!(t["outcome"], "breaks", "{}", checks[1]);
    assert_eq!(t["head"], json!(head));
    // The same with the push recorded while the checker is held.
    c.hold();
    let head2 = c.push_candidate("c1", 11, &[("c1.py", passing)]);
    c.held(&mut cc);
    let head3 = c.push_candidate("c1", 11, &[("c1.py", FIX_C1), ("more.txt", "m\n")]);
    c.release();
    let checks = c.checks(&mut cc, 3);
    assert_eq!(task_of(&checks[2], "c1")["head"], json!(head2));
    assert!(
        c.pending(),
        "a push while the checker ran leaves the check current"
    );
    let checks = c.checks(&mut cc, 4);
    let t = task_of(&checks[3], "c1");
    assert_eq!(t["head"], json!(head3));
    assert_eq!(t["outcome"], "breaks", "{}", checks[3]);
}

// ---- 13. a landing while makibad's request is at the gate -----------------------------------

#[test]
fn a_landing_while_makibads_request_is_at_the_gate_records_no_request() {
    if !pytest_here() {
        return;
    }
    let c = Case::with(
        "cc-gate",
        "def accepts(report):\n    return bool(report.get(\"text\"))\n",
        true,
    );
    let mut cc = c.crosscheck();
    c.checks(&mut cc, 1);
    assert!(!c.pending());
    std::fs::write(c.gh.join("wait"), "").unwrap();
    let mut m = c.auto();
    let w = c.writer();
    wait("makibad's request at the gate", || {
        m.pass(&w).unwrap();
        c.gh.join("reached").exists()
    });
    c.land("other", &[("other.txt", "x\n")], true);
    std::fs::remove_file(c.gh.join("wait")).unwrap();
    wait("the request over", || {
        m.pass(&w).unwrap();
        m.in_flight() == 0
    });
    assert!(
        c.events("merge_attempted").is_empty(),
        "{:?}",
        c.events("merge_attempted")
    );
    assert!(c.events("merge_auto_requested").is_empty());
    assert!(c.pending());
    c.checks(&mut cc, 2);
    c.assert_asked(&mut m);
}

// ---- 14. a recorded landing not yet in the base ---------------------------------------------

#[test]
fn a_recorded_landing_not_in_the_base_holds_the_check() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-not-in-base");
    // Recorded, but origin's main does not hold it yet.
    c.git(&["checkout", "-q", "-b", "elsewhere", "main"]);
    let merge = c.commit(
        "a landing origin's main does not hold yet",
        &[("x.txt", "x\n")],
    );
    c.git(&["checkout", "-q", "main"]);
    c.record_landing("other", &merge);
    let mut cc = c.crosscheck();
    let w = c.writer();
    // A job runs, and writes nothing while the landing is not in the base.
    wait("a job started", || {
        cc.pass(&w).unwrap();
        cc.running()
    });
    wait("the job over", || {
        cc.pass(&w).unwrap();
        !cc.running()
    });
    assert!(
        c.events("crosscheck_ended").is_empty(),
        "{:?}",
        c.events("crosscheck_ended")
    );
    assert!(c.pending());
    // Once origin holds it, the check is written with that landing.
    c.git(&["merge", "-q", "--no-edit", "elsewhere"]);
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    assert_eq!(
        checks[0]["landed_through"].as_i64(),
        Some(c.newest("pr_merged"))
    );
}

// ---- 15. a manifest change ------------------------------------------------------------------

#[test]
fn a_manifest_change_is_named_unchecked_never_broken() {
    if !pytest_here() {
        return;
    }
    let c = Case::bare("cc-manifest", DOOR_LESSONS);
    c.git(&["checkout", "-q", "feature"]);
    let head = c.commit("a dependency", &[("requirements.txt", "requests\n")]);
    c.git(&["update-ref", "refs/pull/7/head", &head]);
    c.git(&["checkout", "-q", "main"]);
    let mut c = c;
    c.head = head.clone();
    {
        let w = c.writer();
        prwatch::register(&w, "fix_pushed", "p", &c.repo, 7, &head).unwrap();
    }
    c.candidate("c1", 11, Some(FIX_C1));
    c.ready();
    let mut cc = c.crosscheck();
    let checks = c.checks(&mut cc, 1);
    let t = task_of(&checks[0], "c1");
    assert_eq!(t["outcome"], "unchecked", "{}", checks[0]);
    let why = t["why"].as_str().unwrap();
    assert!(
        why.contains("requirements.txt") && why.contains("no network"),
        "{why}"
    );
    assert!(!c.state.join("runs").exists(), "the checker ran");
}

// ---- 16. the job's budget -------------------------------------------------------------------

#[test]
fn a_job_past_its_budget_names_the_task_unchecked() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-budget");
    c.hold();
    // A budget of this pass alone: the acceptance checker runs every case in one process.
    let mut cc = c.crosscheck().job_cap(Duration::from_secs(1));
    let checks = c.checks(&mut cc, 1);
    let t = task_of(&checks[0], "c1");
    assert_eq!(t["outcome"], "unchecked", "{}", checks[0]);
    assert!(t["why"].as_str().unwrap().contains("time ran out"), "{t}");
    c.release();
}

// ---- 17. a descendant holding the checker's output ------------------------------------------

#[test]
fn a_stop_returns_while_a_descendant_holds_the_checkers_output() {
    if !pytest_here() {
        return;
    }
    let c = Case::new("cc-linger");
    std::fs::write(c.state.join("linger"), "").unwrap();
    c.hold();
    let mut cc = c.crosscheck();
    c.held(&mut cc);
    wait("the descendant started", || {
        c.state.join("linger.pid").exists()
    });
    let t0 = Instant::now();
    drop(cc);
    let took = t0.elapsed();
    if let Ok(pid) = std::fs::read_to_string(c.state.join("linger.pid"))
        && let Ok(pid) = pid.trim().parse::<i32>()
    {
        // SAFETY: the descendant the stand-in started for this case.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(took < Duration::from_secs(10), "the stop took {took:?}");
    assert!(c.events("crosscheck_ended").is_empty());
    c.release();
}
