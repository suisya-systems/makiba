//! Issue 1530, slice 1: a pull request of a repository without CI lands on the person's own key,
//! always, under both merge approval modes.
//!
//! "Without CI" is a reading the gate makes each time, where it would refuse for "no passed
//! ci_completed": the newest watch result of the pull request is `ci_watch_failed` `no_checks:` at
//! the head, no `ci_completed` was ever recorded for the repository, the base is the project's
//! recorded default branch, neither the base nor the head has a file under `.github/workflows/`,
//! GitHub shows no check, status or unfinished workflow run at either, no required check is
//! expected or read, and no test is declared or was pinned. It only turns that refusal into one
//! warning; every other rule of the gate stays.
//!
//! The gate's world is that of `tests/gate_without_test.rs` (helpers copied): the door on real git
//! repositories, `gh` a stand-in script, each case in a child process of this test binary with the
//! mode set. The Japanese is written as escapes: tools/check_language.py allows none here.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const ACTIONS: i64 = 15368;
const T1: &str = "2026-11-05T01:00:00Z";
/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

const WARNING: &str = "this repository has no CI: nothing but the worker has run this change";
const NOT_TAKEN: &str = "Not taken as a repository without CI: ";
const BY_HAND: &str = "; if it has none, the person merges it in the GitHub web UI";
const EN_CARD: &str = "no CI: only the worker has tried this";
const JA_CARD: &str = "CI \u{306a}\u{3057}: \u{52d5}\u{304b}\u{3057}\u{3066}\u{78ba}\u{304b}\u{3081}\u{305f}\u{306e}\u{306f}\u{4f5c}\u{696d}\u{8005}\u{3060}\u{3051}";
const NO_CHECKS: &str = "no_checks: the head has no check runs and no statuses";

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const WORKFLOW: &str = "on: pull_request\n";

// ---- the gate's world ---------------------------------------------------------------------------

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs`, `<sha>.status` or `<sha>.runs`. `fail-api`
/// makes every `api` call fail.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; cat "$FAKE_GH_DIR/$name/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */status\?*) kind=status; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
if [ -e "$dir/fail-api" ]; then echo "boom" >&2; exit 1; fi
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
        // SAFETY: set once, in the child, before the gate's door reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "0");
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
    person: String,
    operator: String,
}

impl Case {
    /// A repository without CI (code only, plus `files`) on its recorded default branch `main`,
    /// task `t1` a launched code task, and the origin on the branch `feature`.
    fn new(name: &str, files: &[(&str, Option<&str>)]) -> Case {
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
        let run = w
            .upsert_run(&RunUpsert {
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
                "UPDATE projects SET origin_url = ?2, default_branch = 'main' WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [run],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator =
            issue_key(&w, Role::Person, makiba::spec::AGENT_OPERATOR, None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            operator,
        };
        let mut base = vec![("calc.py", Some(BUGGY)), ("README.md", Some("x\n"))];
        base.extend_from_slice(files);
        c.commit("base", &base);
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

    /// Publish HEAD as PR 7's head into `base`, tied to `t1` by a watch.
    fn publish_into(&self, base: &str) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": base, "headRefOid": head, "headRefName": "feature"});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        self.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES
                 (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                rusqlite::params![self.repo, head],
            )
            .unwrap();
        head
    }

    fn publish(&self) -> String {
        self.publish_into("main")
    }

    /// A passed diff review of `head` by the worker of `t1`, recorded as the door records it.
    fn review(&self, head: &str) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    fn event(&self, kind: &str, payload: Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap();
    }

    /// The watch of `head` ended with no result, for `reason`.
    fn watch_failed(&self, head: &str, reason: &str) {
        self.event(
            "ci_watch_failed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "reason": reason}),
        );
    }

    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.event(
            "ci_completed",
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// The common case: one change of the code, published, reviewed, its watch ended `no_checks:`.
    fn ready(&self) -> String {
        self.commit("fix add", &[("calc.py", Some(FIXED))]);
        let head = self.publish();
        self.review(&head);
        self.watch_failed(&head, NO_CHECKS);
        head
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// A check run at `sha` with `status` and `conclusion`.
    fn check(&self, sha: &str, status: &str, conclusion: Option<&str>) {
        self.answer(
            sha,
            "check-runs",
            &[
                json!({"app": ACTIONS, "name": "test", "status": status, "conclusion": conclusion,
                     "completed_at": conclusion.map(|_| T1), "suite": 1, "id": 1}),
            ],
        );
    }

    fn merge(&self, key: &str, tool: bool, args: Value) -> Result<Value, DoorError> {
        self.door.handle(Some(key), "merge", args, None, tool)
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

    /// The secretary's `merge` request for PR 7 at `head`.
    fn request(&self, head: &str) -> Value {
        self.told_ready(7, head);
        self.merge(
            &self.secretary,
            true,
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// `merge approve` of entry `id` with `key`, with the sum of the text it prints now.
    fn approve(&self, key: &str, tool: bool, id: i64) -> Result<Value, DoorError> {
        let printed = makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"));
        self.merge(
            key,
            tool,
            json!({"action": "approve", "id": id, "shown": sha256_hex(&printed)}),
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn attempts(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The statuses of the pending merge entries, oldest first.
    fn entries(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT status FROM pending WHERE kind = 'merge' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// The request answered `pending` with exactly `warnings` warnings, the no-CI one among them; the
/// entry's id.
fn pending(c: &Case, a: &Value, warnings: usize) -> i64 {
    assert_eq!(a["status"], json!("pending"), "{a}");
    let shown = a["warnings"].as_array().unwrap();
    assert_eq!(shown.len(), warnings, "{a}");
    assert!(shown.contains(&json!(WARNING)), "{a}");
    assert_eq!(c.attempts(), 0, "{a}");
    assert_eq!(c.entries(), ["open"], "{a}");
    a["pending_id"].as_i64().unwrap()
}

/// The request was refused, with no entry and no attempt; with `which`, the refusal says the
/// repository was not taken as one without CI, and why.
fn refused(c: &Case, a: &Value, which: &str) {
    assert_eq!(a["status"], json!("refused"), "{}: {a}", c.name);
    let reason = a["reason"].as_str().unwrap();
    assert!(reason.contains("no passed ci_completed"), "{}: {a}", c.name);
    let tail = reason
        .split_once(NOT_TAKEN)
        .unwrap_or_else(|| panic!("{}: {a}", c.name))
        .1;
    assert!(tail.ends_with(BY_HAND), "{}: {a}", c.name);
    assert!(tail.contains(which), "{}: wanted {which:?}: {a}", c.name);
    assert_eq!(c.entries(), Vec::<String>::new(), "{}: {a}", c.name);
    assert_eq!(c.attempts(), 0, "{}: {a}", c.name);
}

// ---- 1. pending, and only the person's key ------------------------------------------------------

fn the_person_alone_lands_it(name: &str, mode: &str) {
    let c = Case::new(name, &[]);
    let head = c.ready();
    let a = c.request(&head);
    let id = pending(&c, &a, 1);
    assert_eq!(a["mode"], json!(mode), "{a}");
    let e = c.approve(&c.secretary, true, id).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    let e = c.approve(&c.operator, false, id).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    assert_eq!(c.attempts(), 0);
    let a = c.approve(&c.person, false, id).unwrap();
    assert_eq!(a["status"], json!("accepted"), "{a}");
    assert_eq!(c.attempts(), 1);
    // The person's own request makes an entry too: a warning, whoever asks.
    let c = Case::new(&format!("{name}own"), &[]);
    let head = c.ready();
    let a = c
        .merge(
            &c.person,
            false,
            json!({"action": "request", "repo": c.repo, "pr": 7, "head": head}),
        )
        .unwrap();
    pending(&c, &a, 1);
}

#[test]
fn under_human_the_person_alone_lands_a_pull_request_without_ci() {
    if !in_mode(
        "human",
        "under_human_the_person_alone_lands_a_pull_request_without_ci",
    ) {
        return;
    }
    the_person_alone_lands_it("human", "human");
}

#[test]
fn under_acceptance_the_person_alone_lands_a_pull_request_without_ci() {
    if !in_mode(
        "acceptance",
        "under_acceptance_the_person_alone_lands_a_pull_request_without_ci",
    ) {
        return;
    }
    the_person_alone_lands_it("accept", "acceptance");
}

// ---- 2. each condition broken alone -------------------------------------------------------------

const NOT_THE_WATCH: &str = "no_checks:";
const HAD_CI: &str = "ci_completed";
const NOT_DEFAULT: &str = "default branch";
const HAS_WORKFLOW: &str = ".github/workflows/";
const GITHUB_SHOWS: &str = "GitHub shows";
const REQUIRED: &str = "required check";
const DECLARES: &str = "declares a test";
const PINNED: &str = "pinned a test";

/// a. Late CI: no watch result yet, a result of another head, or a watch that ended otherwise.
#[test]
fn only_a_watch_that_found_no_checks_at_this_head_counts() {
    if !in_mode(
        "human",
        "only_a_watch_that_found_no_checks_at_this_head_counts",
    ) {
        return;
    }
    let c = Case::new("anone", &[]);
    c.commit("fix add", &[("calc.py", Some(FIXED))]);
    let head = c.publish();
    c.review(&head);
    refused(&c, &c.request(&head), NOT_THE_WATCH);

    let c = Case::new("aolder", &[]);
    let older = c.commit("first", &[("calc.py", Some(FIXED))]);
    c.watch_failed(&older, NO_CHECKS);
    c.commit("second", &[("README.md", Some("y\n"))]);
    let head = c.publish();
    c.review(&head);
    refused(&c, &c.request(&head), NOT_THE_WATCH);

    let c = Case::new("areason", &[]);
    let head = c.ready();
    c.watch_failed(&head, "gh_unreadable: boom");
    refused(&c, &c.request(&head), NOT_THE_WATCH);
}

/// b. CI seen once for this repository, on another pull request.
#[test]
fn a_repository_that_had_ci_on_any_pull_request_keeps_todays_rules() {
    if !in_mode(
        "human",
        "a_repository_that_had_ci_on_any_pull_request_keeps_todays_rules",
    ) {
        return;
    }
    let c = Case::new("bother", &[]);
    let head = c.ready();
    c.ci(3, "passed", &"c".repeat(40));
    refused(&c, &c.request(&head), HAD_CI);
}

/// c. Another base branch than the recorded default one.
#[test]
fn another_base_branch_is_refused() {
    if !in_mode("human", "another_base_branch_is_refused") {
        return;
    }
    let c = Case::new("cbase", &[]);
    c.git(&["branch", "release", "main"]);
    c.commit("fix add", &[("calc.py", Some(FIXED))]);
    let head = c.publish_into("release");
    c.review(&head);
    c.watch_failed(&head, NO_CHECKS);
    refused(&c, &c.request(&head), NOT_DEFAULT);
}

/// d. A workflow at the base that the head removes, and a head that adds one.
#[test]
fn a_workflow_at_the_base_or_at_the_head_is_refused() {
    if !in_mode("human", "a_workflow_at_the_base_or_at_the_head_is_refused") {
        return;
    }
    let ci = ".github/workflows/ci.yml";
    let c = Case::new("dremoves", &[(ci, Some(WORKFLOW))]);
    c.commit("drop CI", &[(ci, None)]);
    let head = c.ready();
    refused(&c, &c.request(&head), HAS_WORKFLOW);

    let c = Case::new("dadds", &[]);
    c.commit("add CI", &[(ci, Some(WORKFLOW))]);
    let head = c.ready();
    refused(&c, &c.request(&head), HAS_WORKFLOW);
}

/// e. Something GitHub shows at the head or at the base's tip, and a read that fails.
#[test]
fn anything_github_shows_at_the_head_or_the_base_is_refused() {
    if !in_mode(
        "human",
        "anything_github_shows_at_the_head_or_the_base_is_refused",
    ) {
        return;
    }
    let c = Case::new("ehead", &[]);
    let head = c.ready();
    c.check(&head, "queued", None);
    refused(&c, &c.request(&head), GITHUB_SHOWS);

    let c = Case::new("ebase", &[]);
    let head = c.ready();
    let base = c.git(&["rev-parse", "main"]);
    c.check(&base, "completed", Some("success"));
    refused(&c, &c.request(&head), GITHUB_SHOWS);

    let c = Case::new("estatus", &[]);
    let head = c.ready();
    let base = c.git(&["rev-parse", "main"]);
    c.answer(
        &base,
        "status",
        &[json!({"context": "ci", "state": "success"})],
    );
    refused(&c, &c.request(&head), GITHUB_SHOWS);

    let c = Case::new("eruns", &[]);
    let head = c.ready();
    c.answer(&head, "runs", &[json!({"status": "in_progress"})]);
    refused(&c, &c.request(&head), GITHUB_SHOWS);

    let c = Case::new("eunread", &[]);
    let head = c.ready();
    std::fs::write(c.gh.join("fail-api"), "").unwrap();
    let a = c.request(&head);
    assert_eq!(a["status"], json!("unavailable"), "{a}");
    assert_eq!(c.entries(), Vec::<String>::new(), "{a}");
    assert_eq!(c.attempts(), 0, "{a}");
}

/// f. A required check expected by the project, or read on the branch.
#[test]
fn a_required_check_is_refused() {
    if !in_mode("human", "a_required_check_is_refused") {
        return;
    }
    let c = Case::new("fexpected", &[]);
    let head = c.ready();
    c.event(
        "config_set",
        json!({"project": c.name, "key": "required_checks", "value": "test"}),
    );
    refused(&c, &c.request(&head), REQUIRED);

    let c = Case::new("fread", &[]);
    let head = c.ready();
    c.event(
        "required_checks_read",
        json!({"project": c.name, "repo": c.repo, "branch": "main", "ok": true, "read": ["test"]}),
    );
    refused(&c, &c.request(&head), REQUIRED);

    // A good read that names none is no required check.
    let c = Case::new("fnone", &[]);
    let head = c.ready();
    c.event(
        "required_checks_read",
        json!({"project": c.name, "repo": c.repo, "branch": "main", "ok": true, "read": []}),
    );
    pending(&c, &c.request(&head), 1);
}

/// g. A declared test, and a test an earlier verdict pinned.
#[test]
fn a_declared_or_pinned_test_is_refused() {
    if !in_mode("human", "a_declared_or_pinned_test_is_refused") {
        return;
    }
    let c = Case::new("gdeclared", &[]);
    c.commit(
        "test: add\n\nAcceptance-Test: tests/test_calc.py",
        &[("tests/test_calc.py", Some("def test_add():\n    pass\n"))],
    );
    let head = c.ready();
    refused(&c, &c.request(&head), DECLARES);

    let c = Case::new("gpinned", &[]);
    let head = c.ready();
    c.event(
        "acceptance_gate",
        json!({"repo": c.repo, "pr": 7, "head": "d".repeat(40), "manifest_commit": "d".repeat(40),
               "paths": ["tests/test_calc.py"], "manifest_digest": "e".repeat(64)}),
    );
    refused(&c, &c.request(&head), PINNED);
}

// ---- 3. checks that appear before the approval ----------------------------------------------------

#[test]
fn checks_that_appear_before_the_approval_decide_it() {
    if !in_mode("human", "checks_that_appear_before_the_approval_decide_it") {
        return;
    }
    for (name, status, conclusion) in [
        ("lrunning", "in_progress", None),
        ("lfailed", "completed", Some("failure")),
    ] {
        let c = Case::new(name, &[]);
        let head = c.ready();
        let id = pending(&c, &c.request(&head), 1);
        c.check(&head, status, conclusion);
        let a = c.approve(&c.person, false, id).unwrap();
        assert_eq!(a["status"], json!("refused"), "{a}");
        assert_eq!(c.attempts(), 0, "{a}");
        assert_eq!(c.entries(), ["open"], "{a}");
    }
    // Passed and recorded: the head is judged by today's rules, which under human allow it.
    let c = Case::new("lpassed", &[]);
    let head = c.ready();
    let id = pending(&c, &c.request(&head), 1);
    c.check(&head, "completed", Some("success"));
    c.answer(
        &head,
        "runs",
        &[
            json!({"wf": 1, "suite": 1, "created": T1, "bases": ["c".repeat(40)],
                 "status": "completed"}),
        ],
    );
    c.ci(7, "passed", &head);
    let a = c.approve(&c.person, false, id).unwrap();
    assert_eq!(a["status"], json!("accepted"), "{a}");
    assert_eq!(c.attempts(), 1);
}

// ---- 4. the review still rules --------------------------------------------------------------------

fn stale_is_refused(name: &str) {
    let c = Case::new(name, &[]);
    let read = c.commit("first", &[("calc.py", Some(FIXED))]);
    c.review(&read);
    c.commit("second", &[("calc.py", Some(BUGGY))]);
    let head = c.publish();
    c.watch_failed(&head, NO_CHECKS);
    let a = c.request(&head);
    assert_eq!(a["status"], json!("refused"), "{a}");
    assert_eq!(a["verdict"], json!("review_missing"), "{a}");
    assert_eq!(c.entries(), Vec::<String>::new(), "{a}");
}

/// PR 7 with no diff review at all; the request's answer.
fn unreviewed(c: &Case) -> Value {
    c.commit("fix add", &[("calc.py", Some(FIXED))]);
    let head = c.publish();
    c.watch_failed(&head, NO_CHECKS);
    c.request(&head)
}

#[test]
fn under_human_the_review_still_rules() {
    if !in_mode("human", "under_human_the_review_still_rules") {
        return;
    }
    stale_is_refused("hstale");
    let c = Case::new("hnone", &[]);
    let a = unreviewed(&c);
    pending(&c, &a, 2);
}

#[test]
fn under_acceptance_the_review_still_rules() {
    if !in_mode("acceptance", "under_acceptance_the_review_still_rules") {
        return;
    }
    stale_is_refused("astale");
    let c = Case::new("anoreview", &[]);
    let a = unreviewed(&c);
    assert_eq!(a["status"], json!("refused"), "{a}");
    assert_eq!(a["verdict"], json!("review_missing"), "{a}");
    assert_eq!(c.entries(), Vec::<String>::new(), "{a}");
}

// ---- 5. the card ----------------------------------------------------------------------------------

#[test]
fn the_card_says_that_only_the_worker_tried_it() {
    if !in_mode("human", "the_card_says_that_only_the_worker_tried_it") {
        return;
    }
    let c = Case::new("card", &[]);
    let head = c.ready();
    pending(&c, &c.request(&head), 1);
    let status = makiba::status_local::read(&c.db).unwrap();
    for (lang, want) in [("en", EN_CARD), ("ja", JA_CARD)] {
        let m = screen::model(&status, NOW_MS, &Words::new(lang));
        let words = m["merges"][0]["card"]["gate_words"].as_str().unwrap();
        assert_eq!(
            words.split(" \u{b7} ").next(),
            Some(want),
            "{lang}: {words}"
        );
    }
}
