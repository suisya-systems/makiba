//! Issue 2252: once the person's yes to an `edits_tests` entry covers every existing test the gate
//! refused a head for (`tests_edited`), makibad asks for the merge of that same head itself.
//!
//! makibad asks for a head once; a request the gate refused counts as that head's request. The
//! yes is read by the gate's own reader (`door::tests_yeses`), so it lets through exactly the files
//! the entries name, the operator's yes counting as the person's (Issue 1201). makibad asks once per
//! newest covering entry; every other condition of its own requests stays (ready, no hold, the
//! newest head).
//!
//! The harness is `tests/merge_refused_not_ready_2042.rs`'s: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder, and `gh` is a
//! stand-in script (`MAKIBA_GH`) that answers from files of the case's folder. The door is called
//! in process; no makibad loop runs, the test calls `AutoMerge::pass` itself. Every case runs under
//! `merge_approval_mode` `acceptance`, in phase stable. The base holds two existing tests; the
//! pull request's fix commit edits one or both of them, which the gate refuses as `tests_edited`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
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

const OLD: &str = "tests/test_old.py";
const TWO: &str = "tests/test_two.py";
const OLD_TEXT: &str = "def test_old():\n    assert 1 == 1\n";
const OLD_EDITED: &str = "def test_old():\n    assert 2 == 2\n";
const TWO_TEXT: &str = "def test_two():\n    assert 3 == 3\n";
const TWO_EDITED: &str = "def test_two():\n    assert 4 == 4\n";

/// The stand-in for `gh`, as `tests/merge_refused_not_ready_2042.rs`'s.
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
    operator: String,
    base: String,
    /// PR 7's head: CI passed, reviewed, told ready; it edits the existing tests `edited`.
    head: String,
}

impl Case {
    /// Task `t1`, in use; PR 7 of `t1` passed CI and its review, edits the existing tests
    /// `edited`, and is told ready for the queue.
    fn new(name: &str, edited: &[(&str, &str)]) -> Case {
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
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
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
            operator,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", BUGGY),
                ("pyproject.toml", "[project]\nname = 'x'\n"),
                (".github/workflows/ci.yml", "on: push\n"),
                (OLD, OLD_TEXT),
                (TWO, TWO_TEXT),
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
        let mut fix = vec![("calc.py", FIXED)];
        fix.extend_from_slice(edited);
        c.commit("fix", &fix);
        c.head = c.ci_all(7);
        c.reviewed(7, &c.head);
        c.read(&c.head);
        c.readiness();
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

    /// A `queue_readiness` `ready` of the head, as the PR watch writes it.
    fn readiness(&self) -> i64 {
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": self.head, "task_id": "t1",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false,
                   "command": Value::Null}),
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

    /// `(id, idem, status, verdict)` of every `merge` request command of makibad's, oldest first.
    fn makibad_requests(&self) -> Vec<(i64, String, String, Option<String>)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT id, idem, status, json_extract(result_json, '$.result.verdict')
                 FROM commands WHERE verb = 'merge' AND actor = 'makibad'
                 AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Run passes until no request of makibad's is in flight and every one it made is recorded.
    fn settle(&self, m: &mut AutoMerge, when: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        // A hang watchdog only: the pass reports the request's end itself.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            if m.in_flight() == 0
                && self.events("merge_auto_requested").len() == self.makibad_requests().len()
            {
                break;
            }
            assert!(Instant::now() < deadline, "{when}: not done within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// makibad asks for the head once and the gate refuses it for the edited tests `paths`.
    fn refused_for_tests(&self, m: &mut AutoMerge, paths: &[&str]) {
        self.settle(m, "the first request");
        let mine = self.makibad_requests();
        assert_eq!(mine.len(), 1, "{mine:?}");
        assert_eq!(mine[0].3.as_deref(), Some("tests_edited"), "{mine:?}");
        let gate = self.events("acceptance_gate");
        let last = gate.last().unwrap();
        assert_eq!(last["verdict"], json!("tests_edited"), "{last}");
        assert_eq!(last["edited_tests"], json!(paths), "{last}");
        // The refused request is the head's request: nothing more is asked of it.
        self.settle(m, "after the refusal");
        assert_eq!(
            self.makibad_requests().len(),
            1,
            "{:?}",
            self.makibad_requests()
        );
    }

    /// The secretary's escalated entry of `t1` that names `tests` in its question and in
    /// `edits_tests`; its id.
    fn tests_entry(&self, tests: &[&str]) -> i64 {
        let question = format!(
            "May the existing tests {} be edited by t1's pull request?",
            tests.join(" and ")
        );
        let id = self
            .door
            .handle(
                Some(&self.secretary),
                "pending",
                json!({"action": "add", "task": "t1", "question": question,
                       "background": "b", "if_yes": "y", "if_no": "n", "recommend": "Yes.",
                       "why": "w", "edits_tests": tests}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pending add: {e:?}"))["id"]
            .as_i64()
            .unwrap();
        self.door
            .handle(
                Some(&self.secretary),
                "pending",
                json!({"action": "escalate", "id": id}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pending escalate: {e:?}"));
        id
    }

    /// `key` answers pending entry `id` through the door.
    fn answer_with(&self, key: &str, id: i64, answer: &str) {
        self.door
            .handle(
                Some(key),
                "answer",
                json!({"id": id, "answer": answer}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("answer: {e:?}"));
    }

    /// The secretary's verb `name` with `args`.
    fn tool(&self, name: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), name, args, None, true)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"))
    }

    /// makibad's second request: asked on entry `entry`, allowed by the gate, one attempt; the
    /// notice names `entries`. A further pass asks nothing.
    fn asked_again(&self, m: &mut AutoMerge, entry: i64, entries: &[i64], when: &str) {
        self.settle(m, when);
        let mine = self.makibad_requests();
        assert_eq!(mine.len(), 2, "{when}: {mine:?}");
        assert_eq!(
            mine[1].1,
            format!("{}#tests-{entry}", auto_merge_idem(&self.repo, &self.head)),
            "{when}: {mine:?}"
        );
        assert_eq!(mine[1].2, "accepted", "{when}: {mine:?}");
        assert_eq!(self.events("merge_attempted").len(), 1, "{when}");
        let recorded = self.events("merge_auto_requested");
        assert_eq!(recorded.len(), 2, "{when}: {recorded:?}");
        assert_eq!(recorded[1]["status"], json!("accepted"), "{when}");
        let body: String = self
            .conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'notice'
                   AND body LIKE 'makibad asked for the merge of %' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let named: Vec<String> = entries.iter().map(i64::to_string).collect();
        assert!(
            body.contains(&format!("pending entries {}", named.join(", "))),
            "{when}: {body}"
        );
        self.settle(m, "after the second request");
        assert_eq!(
            self.makibad_requests().len(),
            2,
            "{when}: asked a third time"
        );
    }

    /// Nothing more than the refused request is asked.
    fn asks_nothing(&self, m: &mut AutoMerge, when: &str) {
        self.settle(m, when);
        let mine = self.makibad_requests();
        assert_eq!(mine.len(), 1, "{when}: {mine:?}");
        assert!(self.events("merge_attempted").is_empty(), "{when}");
    }
}

/// makibad's idem of its first request of `head` of PR 7.
fn auto_merge_idem(repo: &str, head: &str) -> String {
    format!(
        "{}{}#7@{head}",
        auto_merge::IDEM_PREFIX,
        repo.to_ascii_lowercase()
    )
}

fn no_time(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), Duration::ZERO)
}

#[test]
fn the_persons_yes_after_a_tests_edited_refusal_is_asked_for_again() {
    let c = Case::new("person", &[(OLD, OLD_EDITED)]);
    let mut m = no_time(&c);
    c.refused_for_tests(&mut m, &[OLD]);

    let entry = c.tests_entry(&[OLD]);
    c.answer_with(&c.person, entry, "yes");
    c.asked_again(&mut m, entry, &[entry], "after the person's yes");
}

#[test]
fn the_operators_yes_counts_the_same() {
    let c = Case::new("operator", &[(OLD, OLD_EDITED)]);
    let mut m = no_time(&c);
    c.refused_for_tests(&mut m, &[OLD]);

    let entry = c.tests_entry(&[OLD]);
    c.answer_with(&c.operator, entry, "yes");
    c.asked_again(&mut m, entry, &[entry], "after the operator's yes");
}

#[test]
fn a_yes_that_names_fewer_files_asks_nothing_until_another_covers_them() {
    let c = Case::new("fewer", &[(OLD, OLD_EDITED), (TWO, TWO_EDITED)]);
    let mut m = no_time(&c);
    c.refused_for_tests(&mut m, &[OLD, TWO]);

    let first = c.tests_entry(&[OLD]);
    c.answer_with(&c.person, first, "yes");
    c.asks_nothing(&mut m, "a yes to one of the two edited tests");

    let second = c.tests_entry(&[TWO]);
    c.answer_with(&c.person, second, "yes");
    c.asked_again(
        &mut m,
        second,
        &[first, second],
        "a yes to the other one too",
    );
}

#[test]
fn a_no_asks_nothing() {
    let c = Case::new("no", &[(OLD, OLD_EDITED)]);
    let mut m = no_time(&c);
    c.refused_for_tests(&mut m, &[OLD]);

    let entry = c.tests_entry(&[OLD]);
    c.answer_with(&c.person, entry, "no");
    c.asks_nothing(&mut m, "after the person's no");
}

#[test]
fn a_hold_keeps_it_until_lifted() {
    let c = Case::new("hold", &[(OLD, OLD_EDITED)]);
    let mut m = no_time(&c);
    c.refused_for_tests(&mut m, &[OLD]);

    let held = c.tool(
        "merge",
        json!({"action": "hold", "repo": c.repo, "pr": 7, "reason": "the person checks it first"}),
    );
    assert_eq!(held["status"], json!("held"), "{held}");
    let entry = c.tests_entry(&[OLD]);
    c.answer_with(&c.person, entry, "yes");
    c.asks_nothing(&mut m, "under a hold");

    let lifted = c.tool("merge", json!({"action": "lift", "repo": c.repo, "pr": 7}));
    assert_eq!(lifted["status"], json!("lifted"), "{lifted}");
    c.asked_again(&mut m, entry, &[entry], "after the lift");
}

#[test]
fn a_newer_head_is_not_the_refused_one() {
    let c = Case::new("newer", &[(OLD, OLD_EDITED)]);
    let mut m = no_time(&c);
    c.refused_for_tests(&mut m, &[OLD]);

    let newer = c.commit("more", &[("calc.py", "def add(a, b):\n    return b + a\n")]);
    c.append(
        "fix_pushed",
        json!({"repo": c.repo, "pr": 7, "head_oid": newer, "task_id": "t1"}),
    );
    let entry = c.tests_entry(&[OLD]);
    c.answer_with(&c.person, entry, "yes");
    c.asks_nothing(&mut m, "after a newer head");
}
