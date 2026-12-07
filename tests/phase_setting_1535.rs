//! Issue 1535: the person sets each project's phase. In a project in phase `early`, under
//! `merge_approval_mode` `acceptance`, a head whose only stop is an edit of everyday test files
//! lands, is recorded on its attempt (`phase_passed`), and is listed once it has landed. A test
//! file is everyday only when the base holds a readable `.github/trust-paths` that does not name
//! it. In phase `stable` (unset) everything is as before. Only the person sets the phase.
//!
//! The helpers are those of `tests/gate_design_tests_approval.rs`, copied (that file keeps its
//! own).

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::lines::{ENTRIES, Holder};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";
const ONE: &str = "def test_it():\n    assert True\n";
const TWO: &str = "def test_it():\n    assert 1 == 1\n";

/// An existing test the list does not name.
const EVERYDAY: &str = "tests/test_other.py";
/// An existing test helper the list does not name.
const HELPER: &str = "tests/other.py";
/// An existing test the list names.
const LISTED: &str = "tests/test_listed.py";
/// A test under a folder that is a trust boundary of every project.
const BUILT_IN: &str = ".claude/tests/test_x.py";
const LIST: &str = ".github/trust-paths";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; cat "$FAKE_GH_DIR/$name/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
exit 0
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
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        assert_eq!(
            std::env::var(gate::MODE_ENV).as_deref(),
            Ok(mode),
            "the child runs in its mode"
        );
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{test} in mode {mode} failed:\n{text}"
    );
    assert!(
        text.contains("1 passed"),
        "{test} did not run in the child:\n{text}"
    );
    false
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

/// One pull request's world: an origin, the project's clone, `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    person: String,
    operator: String,
    base: String,
}

/// The base of a case: the bug, the list (when `list`), and the tests above.
fn base_files(list: bool) -> Vec<(&'static str, Option<&'static str>)> {
    let mut files = vec![
        ("calc.py", Some(BUGGY)),
        ("pyproject.toml", Some("[project]\nname = 'x'\n")),
        (".github/workflows/ci.yml", Some("on: push\n")),
        (EVERYDAY, Some(ONE)),
        (HELPER, Some(ONE)),
        (LISTED, Some(ONE)),
        (BUILT_IN, Some(ONE)),
    ];
    if list {
        files.push((LIST, Some("# safety\ntests/test_listed.py\n")));
    }
    files
}

impl Case {
    fn new(name: &str) -> Case {
        Case::with_base(name, &base_files(true))
    }

    fn with_base(name: &str, files: &[(&str, Option<&str>)]) -> Case {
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
        let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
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
            worker,
            person,
            operator,
            base: String::new(),
        };
        c.base = c.commit("base", files);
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

    fn answer_gh(&self, sha: &str, kind: &str, line: &Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    fn event(&self, kind: &str, payload: &Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    }

    /// The test commit, the fix and a commit of `files`; PR 7 whose earlier commits failed CI and
    /// whose head passed, tied to the code task `t1`, its head reviewed with `major` majors.
    fn pull_request(&self, files: &[(&str, Option<&str>)], major: i64) -> String {
        self.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
        let head = self.commit("more", files);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer_gh(
                sha,
                "check-runs",
                &json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                        "completed_at": T1, "suite": 1}),
            );
            self.answer_gh(
                sha,
                "runs",
                &json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
            );
            self.event(
                "ci_completed",
                &json!({"repo": self.repo, "pr": 7, "head_oid": sha,
                        "status": if ok { "passed" } else { "failed" },
                        "fail_count": 0, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            );
        }
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 't1-s1', 'code', 'fake',
                         'b', '/nonexistent', 'verified')",
                [],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 VALUES (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                [self.repo.as_str(), head.as_str()],
            )
            .unwrap();
        let review = json!({"result": {"verdict": "passed", "kind": "diff", "reader": "codex",
            "round": 1, "allowed": 3, "head": head,
            "findings": {"blocker": 0, "major": major, "minor": 0}}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [makiba::spec::worker_agent_id("t1"), review.to_string()],
            )
            .unwrap();
        head
    }

    /// Make `t1` a task of a range of this project approved under `mode`.
    fn in_range(&self, mode: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', ?2, 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [self.name.as_str(), mode],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE task_id = 't1'",
                [w.conn().last_insert_rowid()],
            )
            .unwrap();
    }

    /// A command; the secretary's merge request alone comes as a tool call.
    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        let tool = key == self.secretary && verb == "merge";
        self.door.handle(Some(key), verb, args, None, tool)
    }

    fn config(&self, key: &str, action: &str, value: Option<&str>) -> Result<Value, DoorError> {
        let mut args = json!({"action": action, "key": "phase", "project": self.name});
        if let Some(v) = value {
            args["value"] = json!(v);
        }
        self.call(key, "config", args)
    }

    /// The person sets the phase; the answer.
    fn set_phase(&self, phase: &str) -> Value {
        self.config(&self.person, "set", Some(phase))
            .unwrap_or_else(|e| panic!("config set phase: {e:?}"))
    }

    fn phase(&self) -> Value {
        self.config(&self.person, "get", None)
            .unwrap_or_else(|e| panic!("config get phase: {e:?}"))
    }

    fn gate(&self, head: &str) -> Value {
        self.call(
            &self.person,
            "gate",
            json!({"repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    fn request(&self, head: &str) -> Value {
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// `(id, payload)` of each `merge_attempted`, oldest first.
    fn attempts(&self) -> Vec<(i64, Value)> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT id, payload_json FROM events WHERE kind = 'merge_attempted' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|row| {
                let (id, text): (i64, String) = row.unwrap();
                (id, serde_json::from_str(&text).unwrap())
            })
            .collect()
    }

    /// The statuses of the `tests` stops makibad wrote.
    fn tests_stops(&self) -> Vec<String> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT status FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'tests' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The PR watch's record of a landing of PR 7.
    fn landed(&self, head: &str, via: &str, attempt: Option<i64>) {
        let mut payload = json!({"repo": self.repo, "pr": 7, "head_oid": head,
                                 "merged_at": T1, "merged_via": via});
        if let Some(a) = attempt {
            payload["attempt"] = json!(a);
        }
        self.event("pr_merged", &payload);
    }
}

fn assert_refused_for_tests(c: &Case, v: &Value) {
    assert_eq!(
        (&v["status"], &v["verdict"]),
        (&json!("refused"), &json!("tests_edited")),
        "{v}"
    );
    assert!(c.attempts().is_empty(), "{v}");
}

/// The request was accepted with one attempt whose `phase_passed` is `paths`.
fn assert_let_through(c: &Case, v: &Value, paths: &[&str]) -> i64 {
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let attempts = c.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0].1["phase_passed"], json!(paths), "{attempts:?}");
    attempts[0].0
}

#[test]
fn only_the_person_sets_the_phase_and_unset_is_stable() {
    let c = Case::new("phwho");
    assert_eq!(c.phase()["value"], json!("stable"));
    for key in [&c.secretary, &c.worker, &c.operator] {
        let e = c
            .config(key, "set", Some("early"))
            .expect_err("an agent sets no phase");
        assert_eq!(e.kind.as_str(), "denied", "{e:?}");
    }
    let e = c
        .config(&c.person, "set", Some("loose"))
        .expect_err("a third phase");
    assert_eq!(e.kind.as_str(), "usage", "{e:?}");
    assert_eq!(c.phase()["value"], json!("stable"));
    c.set_phase("early");
    assert_eq!(c.phase()["value"], json!("early"));
    assert_eq!(c.phase()["let_through"], json!([]));
}

#[test]
fn an_everyday_test_edit_stops_while_stable_and_lands_while_early() {
    let name = "an_everyday_test_edit_stops_while_stable_and_lands_while_early";
    if !in_mode("acceptance", name) {
        return;
    }
    let c = Case::new("phedit");
    c.in_range("acceptance");
    let head = c.pull_request(&[(EVERYDAY, Some(TWO))], 0);
    let v = c.gate(&head);
    assert_eq!(v["verdict"], json!("tests_edited"), "{v}");
    assert_eq!(c.tests_stops(), ["escalated"]);
    c.set_phase("early");
    let v = c.gate(&head);
    assert_eq!(v["allow"], json!(true), "{v}");
    assert!(
        v["reason"].as_str().unwrap().contains(&format!(
            "phase early: these edits of everyday tests go on and are noted: {EVERYDAY}"
        )),
        "{v}"
    );
    assert_eq!(c.tests_stops(), ["withdrawn"]);
    assert!(c.attempts().is_empty(), "the gate query attempts nothing");
    let v = c.request(&head);
    assert_let_through(&c, &v, &[EVERYDAY]);
}

#[test]
fn a_changed_everyday_helper_asks_no_key_while_early() {
    if !in_mode(
        "acceptance",
        "a_changed_everyday_helper_asks_no_key_while_early",
    ) {
        return;
    }
    let c = Case::new("phhelper");
    c.set_phase("early");
    let head = c.pull_request(&[(HELPER, Some(TWO))], 0);
    let v = c.request(&head);
    assert_let_through(&c, &v, &[HELPER]);
}

/// Early, and the edit of `files` is refused for the tests as in `stable`.
fn still_refused(name: &str, base: bool, files: &[(&str, Option<&str>)], major: i64) {
    let c = Case::with_base(name, &base_files(base));
    c.set_phase("early");
    let head = c.pull_request(files, major);
    let v = c.request(&head);
    assert_refused_for_tests(&c, &v);
}

#[test]
fn what_is_not_everyday_is_refused_while_early() {
    if !in_mode("acceptance", "what_is_not_everyday_is_refused_while_early") {
        return;
    }
    still_refused("phlisted", true, &[(LISTED, Some(TWO))], 0);
    still_refused("phremoved", true, &[(EVERYDAY, None)], 0);
    still_refused("phbuiltin", true, &[(BUILT_IN, Some(TWO))], 0);
    still_refused("phnolist", false, &[(EVERYDAY, Some(TWO))], 0);
    still_refused("phmajor", true, &[(EVERYDAY, Some(TWO))], 1);
    still_refused(
        "phmix",
        true,
        &[(EVERYDAY, Some(TWO)), (LISTED, Some(TWO))],
        0,
    );
}

#[test]
fn a_change_of_the_safety_list_needs_the_persons_key_in_either_phase() {
    if !in_mode(
        "acceptance",
        "a_change_of_the_safety_list_needs_the_persons_key_in_either_phase",
    ) {
        return;
    }
    for (name, phase) in [("phliststable", "stable"), ("phlistearly", "early")] {
        let c = Case::new(name);
        c.set_phase(phase);
        let head = c.pull_request(&[(LIST, Some("# safety\n"))], 0);
        let v = c.request(&head);
        assert_eq!(v["status"], json!("pending"), "{phase}: {v}");
        assert!(
            v["warnings"].to_string().contains(
                "the pull request changes the list of safety tests (.github/trust-paths)"
            ),
            "{phase}: {v}"
        );
        assert!(c.attempts().is_empty(), "{phase}: {v}");
    }
}

#[test]
fn under_human_the_phase_changes_nothing() {
    if !in_mode("human", "under_human_the_phase_changes_nothing") {
        return;
    }
    let c = Case::new("phhuman");
    c.set_phase("early");
    let head = c.pull_request(&[(EVERYDAY, Some(TWO))], 0);
    let v = c.request(&head);
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert!(c.attempts().is_empty(), "{v}");
}

#[test]
fn what_went_on_is_listed_once_it_landed_and_at_the_switch() {
    if !in_mode(
        "acceptance",
        "what_went_on_is_listed_once_it_landed_and_at_the_switch",
    ) {
        return;
    }
    let c = Case::new("phlist");
    c.set_phase("early");
    let head = c.pull_request(&[(EVERYDAY, Some(TWO))], 0);
    let v = c.request(&head);
    let attempt = assert_let_through(&c, &v, &[EVERYDAY]);
    assert_eq!(c.phase()["let_through"], json!([]), "not landed yet");
    c.landed(&head, "gate", Some(attempt));
    let row = json!([{"repo": c.repo, "pr": 7, "paths": [EVERYDAY], "landed_at": T1}]);
    assert_eq!(c.phase()["let_through"], row);
    // Set early again: the same period.
    c.set_phase("early");
    assert_eq!(c.phase()["let_through"], row);
    assert_eq!(c.set_phase("stable")["let_through"], row);
    // A stable project still lists the last early period.
    assert_eq!(c.phase()["let_through"], row);
    // A new early period starts empty.
    c.set_phase("early");
    assert_eq!(c.phase()["let_through"], json!([]));
}

#[test]
fn a_landing_the_person_decided_is_not_listed() {
    if !in_mode("acceptance", "a_landing_the_person_decided_is_not_listed") {
        return;
    }
    // Another warning is left: the person approves the merge with their key.
    let c = Case::new("phapproved");
    c.set_phase("early");
    c.in_range("human");
    let head = c.pull_request(&[(EVERYDAY, Some(TWO))], 0);
    let v = c.request(&head);
    assert_eq!(v["status"], json!("pending"), "{v}");
    let id = v["pending_id"].as_i64().unwrap();
    let sum: String = Connection::open(&c.db)
        .unwrap()
        .query_row(
            "SELECT json_extract(context_json, '$.text_sum') FROM pending WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let v = c
        .call(
            &c.person,
            "merge",
            json!({"action": "approve", "id": id, "shown": sum}),
        )
        .unwrap_or_else(|e| panic!("merge approve: {e:?}"));
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let (attempt, payload) = c.attempts().pop().unwrap();
    assert_eq!(payload["phase_passed"], Value::Null, "{payload}");
    c.landed(&head, "gate", Some(attempt));
    assert_eq!(c.phase()["let_through"], json!([]));

    // A refused head merged by hand in the web UI.
    let c = Case::new("phhand");
    c.set_phase("early");
    let head = c.pull_request(&[(LISTED, Some(TWO))], 0);
    let v = c.request(&head);
    assert_refused_for_tests(&c, &v);
    c.landed(&head, "hand", None);
    assert_eq!(c.phase()["let_through"], json!([]));
}

#[test]
fn makibas_own_list_names_the_tests_that_guard_safety() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let list = std::fs::read_to_string(root.join(LIST)).unwrap();
    let listed = |p: &str| {
        list.lines()
            .any(|l| l == p || (l.ends_with('/') && p.starts_with(l)))
    };
    let named = ENTRIES
        .iter()
        .flat_map(|e| e.holders)
        .filter_map(|h| match h {
            Holder::Test { file, .. } => Some(file.to_string()),
            _ => None,
        });
    let by_name = std::fs::read_dir(root.join("tests"))
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_file())
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| {
            [
                "gate_",
                "acceptance_",
                "test_acceptance",
                "merge_",
                "role_settings",
                "secretary_surface",
            ]
            .iter()
            .any(|p| n.starts_with(p))
                || n.contains("hook")
        })
        .map(|n| format!("tests/{n}"));
    let missing: std::collections::BTreeSet<String> =
        named.chain(by_name).filter(|p| !listed(p)).collect();
    assert!(
        missing.is_empty(),
        "tests that guard safety and are not in {LIST}: {missing:?}"
    );
}
