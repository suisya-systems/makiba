//! Issue 1539, slice 1: a repository whose workflows only publish goes on as one without CI.
//!
//! Beside the plain reading of Issue 1530 (no workflow, nothing on GitHub), the merge gate takes a
//! repository as a publishing one only when every workflow under `.github/workflows/` starts on a
//! push to the recorded default branch (and, if it says so, by hand) in the one accepted spelling,
//! the head leaves them as the base has them, GitHub shows nothing at the head, and the base's tip
//! shows only runs of those files. makiba cannot tell publishing from testing after a landing, so
//! the one warning of the pending entry says what the person's yes also says, naming each file
//! with its object id; only the person's key approves it, under both merge approval modes.
//!
//! The gate's world is that of `tests/gate_without_ci.rs` (helpers copied). The Japanese is written
//! as escapes: tools/check_language.py allows none here.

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

const NOW_MS: i64 = 1_795_514_400_000;

const PLAIN_WARNING: &str = "this repository has no CI: nothing but the worker has run this change";
const NOT_TAKEN: &str = "Not taken as a repository without CI: ";
const EN_CARD: &str =
    "no CI: only the worker has tried this; a yes also says the automation only publishes";
const JA_CARD: &str = "CI \u{306a}\u{3057}: \u{52d5}\u{304b}\u{3057}\u{3066}\u{78ba}\u{304b}\u{3081}\u{305f}\u{306e}\u{306f}\u{4f5c}\u{696d}\u{8005}\u{3060}\u{3051}\u{3002}\u{627f}\u{8a8d}\u{3059}\u{308b}\u{3068}\u{3001}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{516c}\u{958b}\u{3059}\u{308b}\u{3060}\u{3051}\u{3068}\u{8a8d}\u{3081}\u{305f}\u{3053}\u{3068}\u{306b}\u{3082}\u{306a}\u{308b}";
const NO_CHECKS: &str = "no_checks: the head has no check runs and no statuses";

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";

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

    fn merge(&self, key: &str, tool: bool, args: Value) -> Result<Value, DoorError> {
        self.door.handle(Some(key), "merge", args, None, tool)
    }

    /// The secretary's `merge` request for PR 7 at `head`.
    fn request(&self, head: &str) -> Value {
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

// ---- the publishing repository --------------------------------------------------------------------

const DEPLOY: &str = ".github/workflows/deploy.yml";

/// The shape of GitHub's own starter for publishing a site, with its comments.
const INLINE: &str = "# Publish the site\nname: Deploy\n\non:\n  # after a change is in\n  push:\n    branches: [\"main\"]\n\n  # by hand\n  workflow_dispatch:\n\npermissions:\n  contents: read\n  pages: write\n\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/deploy-pages@v4\n";
/// The same trigger with the branch as a block item, nothing but `push`.
const BLOCK: &str = "name: Deploy\non:\n  push:\n    branches:\n      - main\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n    steps:\n      - run: ./publish.sh\n";

/// A check run of GitHub Actions, as the gate's read of the commit's checks prints it.
fn actions_check(app: &str) -> Value {
    json!({"app": app, "name": "deploy", "status": "completed", "conclusion": "success", "id": 1})
}

fn run_of(path: &str, status: &str) -> Value {
    json!({"status": status, "path": path})
}

/// A repository whose base holds `files`, with a ready pull request, and the base's tip showing
/// the publishing of the previous landing.
fn site(name: &str, files: &[(&str, Option<&str>)]) -> (Case, String) {
    let c = Case::new(name, files);
    let head = c.ready();
    let base = c.git(&["rev-parse", "main"]);
    c.answer(&base, "check-runs", &[actions_check("github-actions")]);
    c.answer(&base, "runs", &[run_of(DEPLOY, "completed")]);
    (c, head)
}

/// The one warning of a publishing repository whose workflows are `paths`, as the base holds them.
fn warning(c: &Case, paths: &[&str]) -> String {
    let list: Vec<String> = paths
        .iter()
        .map(|p| {
            let id = c.git(&["rev-parse", &format!("main:{p}")]);
            format!("{p} at {}", &id[..12])
        })
        .collect();
    format!(
        "nothing checked this change before landing: only the worker has run it. Approving also says that this repository's automation only publishes ({})",
        list.join(", ")
    )
}

fn pending_with(c: &Case, a: &Value, want: &str) -> i64 {
    assert_eq!(a["status"], json!("pending"), "{}: {a}", c.name);
    assert_eq!(a["warnings"], json!([want]), "{}: {a}", c.name);
    assert_eq!(c.attempts(), 0, "{a}");
    assert_eq!(c.entries(), ["open"], "{a}");
    a["pending_id"].as_i64().unwrap()
}

fn refused(c: &Case, a: &Value, which: &str) {
    assert_eq!(a["status"], json!("refused"), "{}: {a}", c.name);
    let reason = a["reason"].as_str().unwrap();
    let tail = reason
        .split_once(NOT_TAKEN)
        .unwrap_or_else(|| panic!("{}: {a}", c.name))
        .1;
    assert!(tail.contains(which), "{}: wanted {which:?}: {a}", c.name);
    assert_eq!(c.entries(), Vec::<String>::new(), "{}: {a}", c.name);
    assert_eq!(c.attempts(), 0, "{}: {a}", c.name);
}

// ---- 1. pending, and only the person's key --------------------------------------------------------

fn the_person_alone_lands_a_site(prefix: &str, mode: &str) {
    for (kind, text) in [("inline", INLINE), ("block", BLOCK)] {
        let (c, head) = site(&format!("{prefix}{kind}"), &[(DEPLOY, Some(text))]);
        let a = c.request(&head);
        let id = pending_with(&c, &a, &warning(&c, &[DEPLOY]));
        assert_eq!(a["mode"], json!(mode), "{a}");
        let e = c.approve(&c.secretary, true, id).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
        let e = c.approve(&c.operator, false, id).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
        assert_eq!(c.attempts(), 0);
        let a = c.approve(&c.person, false, id).unwrap();
        assert_eq!(a["status"], json!("accepted"), "{a}");
        assert_eq!(c.attempts(), 1);
    }
    // The publishing of the previous landing still going does not stand in the way.
    let (c, head) = site(&format!("{prefix}going"), &[(DEPLOY, Some(INLINE))]);
    let base = c.git(&["rev-parse", "main"]);
    c.answer(&base, "runs", &[run_of(DEPLOY, "in_progress")]);
    pending_with(&c, &c.request(&head), &warning(&c, &[DEPLOY]));
    // Nothing has run at the base's tip yet, and two publishing workflows are both named.
    let other = ".github/workflows/notes.yaml";
    let c = Case::new(
        &format!("{prefix}two"),
        &[(DEPLOY, Some(INLINE)), (other, Some(BLOCK))],
    );
    let head = c.ready();
    pending_with(&c, &c.request(&head), &warning(&c, &[DEPLOY, other]));
}

#[test]
fn under_human_the_person_alone_lands_a_publishing_repository() {
    if !in_mode(
        "human",
        "under_human_the_person_alone_lands_a_publishing_repository",
    ) {
        return;
    }
    the_person_alone_lands_a_site("human", "human");
}

#[test]
fn under_acceptance_the_person_alone_lands_a_publishing_repository() {
    if !in_mode(
        "acceptance",
        "under_acceptance_the_person_alone_lands_a_publishing_repository",
    ) {
        return;
    }
    the_person_alone_lands_a_site("accept", "acceptance");
}

// ---- 2. what may check a change keeps today's rules -----------------------------------------------

#[test]
fn a_workflow_outside_the_one_accepted_form_is_refused() {
    if !in_mode(
        "human",
        "a_workflow_outside_the_one_accepted_form_is_refused",
    ) {
        return;
    }
    let forms = [
        // A push to every branch whose filter skips this head: nothing shows there.
        "on:\n  push:\n    paths: [\"site/**\"]\n",
        "on:\n  push:\n    branches: [main]\n    paths: [\"site/**\"]\n",
        "on:\n  push:\n",
        "on:\n  push:\n    branches: [release]\n",
        "on:\n  push:\n    branches: [main, release]\n",
        "on:\n  push:\n    branches:\n      - main\n      - release\n",
        "on:\n  push:\n    branches: [\"**\"]\n",
        "on:\n  push:\n    branches-ignore: [gh-pages]\n",
        "on:\n  push:\n    tags: [\"v*\"]\n",
        "on:\n  pull_request:\n    paths: [\"src/**\"]\n",
        "on:\n  push:\n    branches: [main]\n  pull_request_target:\n",
        "on:\n  push:\n    branches: [main]\n  merge_group:\n",
        "on:\n  workflow_dispatch:\n",
        "on:\n  push:\n    branches: [main]\n  schedule:\n    - cron: \"0 0 * * *\"\n",
        "on: push\n",
        "on: [push]\n",
        "\"on\":\n  push:\n    branches: [main]\n",
        "on:\n  push:\n    branches: [main] # only main\n",
        "on:\n  push:\n    branches: &b [main]\n",
        "on:\n  push:\n    branches: [main]\n\"o\\x6E\": pull_request\n",
        "on:\n  push:\n    branches: [main]\n? on\n: pull_request\n",
        "on:\n  push:\n    branches: [main]\non:\n  pull_request:\n",
        "on:\n  push:\n    branches: [main]\r  pull_request:\n",
    ];
    for (i, text) in forms.iter().enumerate() {
        let (c, head) = site(&format!("form{i}"), &[(DEPLOY, Some(text))]);
        refused(&c, &c.request(&head), DEPLOY);
    }
    // One accepted file beside one that is not.
    let check = ".github/workflows/test.yml";
    let (c, head) = site(
        "beside",
        &[(DEPLOY, Some(INLINE)), (check, Some("on: pull_request\n"))],
    );
    refused(&c, &c.request(&head), check);
}

#[test]
fn a_head_that_changes_the_automation_is_refused() {
    if !in_mode("human", "a_head_that_changes_the_automation_is_refused") {
        return;
    }
    let added = ".github/workflows/more.yml";
    for (name, path, text) in [
        ("hadds", added, Some(BLOCK)),
        ("hchanges", DEPLOY, Some(BLOCK)),
        ("hremoves", DEPLOY, None),
    ] {
        let c = Case::new(name, &[(DEPLOY, Some(INLINE))]);
        c.commit("automation", &[(path, text)]);
        let head = c.ready();
        refused(&c, &c.request(&head), ".github/workflows/");
    }
}

#[test]
fn anything_at_the_head_or_not_publishing_at_the_base_is_refused() {
    if !in_mode(
        "human",
        "anything_at_the_head_or_not_publishing_at_the_base_is_refused",
    ) {
        return;
    }
    let files = [(DEPLOY, Some(INLINE))];
    let (c, head) = site("scheck", &files);
    c.answer(&head, "check-runs", &[actions_check("github-actions")]);
    refused(&c, &c.request(&head), "GitHub shows");

    let (c, head) = site("sstatus", &files);
    c.answer(
        &head,
        "status",
        &[json!({"context": "x", "state": "success"})],
    );
    refused(&c, &c.request(&head), "GitHub shows");

    let (c, head) = site("sgoing", &files);
    c.answer(&head, "runs", &[run_of(DEPLOY, "queued")]);
    refused(&c, &c.request(&head), "GitHub shows");

    let (c, head) = site("bstatus", &files);
    let base = c.git(&["rev-parse", "main"]);
    c.answer(
        &base,
        "status",
        &[json!({"context": "host", "state": "success"})],
    );
    refused(&c, &c.request(&head), "GitHub shows");

    let (c, head) = site("bapp", &files);
    let base = c.git(&["rev-parse", "main"]);
    c.answer(&base, "check-runs", &[actions_check("another-service")]);
    refused(&c, &c.request(&head), "GitHub shows");

    let (c, head) = site("bpath", &files);
    let base = c.git(&["rev-parse", "main"]);
    c.answer(
        &base,
        "runs",
        &[run_of("dynamic/github-code-scanning/codeql", "completed")],
    );
    refused(&c, &c.request(&head), "GitHub shows");

    let (c, head) = site("bhadci", &files);
    c.ci(3, "passed", &"c".repeat(40));
    refused(&c, &c.request(&head), "ci_completed");
}

// ---- 3. the approval is of the automation that was named ------------------------------------------

#[test]
fn automation_that_changed_after_the_entry_is_not_approved() {
    if !in_mode(
        "human",
        "automation_that_changed_after_the_entry_is_not_approved",
    ) {
        return;
    }
    let (c, head) = site("later", &[(DEPLOY, Some(INLINE))]);
    let id = pending_with(&c, &c.request(&head), &warning(&c, &[DEPLOY]));
    c.git(&["checkout", "-q", "main"]);
    c.commit("another way to publish", &[(DEPLOY, Some(BLOCK))]);
    c.git(&["checkout", "-q", "feature"]);
    let a = c.approve(&c.person, false, id).unwrap();
    assert_ne!(a["status"], json!("accepted"), "{a}");
    assert_eq!(c.attempts(), 0, "{a}");
}

// ---- 4. the card, and a repository with no automation ---------------------------------------------

fn card(c: &Case) -> Vec<String> {
    let status = makiba::status_local::read(&c.db).unwrap();
    ["en", "ja"]
        .iter()
        .map(|lang| {
            let m = screen::model(&status, NOW_MS, &Words::new(lang));
            let words = m["merges"][0]["card"]["gate_words"].as_str().unwrap();
            words.split(" \u{b7} ").next().unwrap().to_string()
        })
        .collect()
}

#[test]
fn the_card_says_what_a_yes_also_says() {
    if !in_mode("human", "the_card_says_what_a_yes_also_says") {
        return;
    }
    let (c, head) = site("card", &[(DEPLOY, Some(INLINE))]);
    pending_with(&c, &c.request(&head), &warning(&c, &[DEPLOY]));
    assert_eq!(card(&c), [EN_CARD, JA_CARD]);
}

#[test]
fn a_repository_with_no_automation_is_asked_as_before() {
    if !in_mode(
        "human",
        "a_repository_with_no_automation_is_asked_as_before",
    ) {
        return;
    }
    let c = Case::new("plain", &[]);
    let head = c.ready();
    pending_with(&c, &c.request(&head), PLAIN_WARNING);
    assert_eq!(card(&c)[0], "no CI: only the worker has tried this");
}
