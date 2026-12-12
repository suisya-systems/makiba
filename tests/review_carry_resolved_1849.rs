//! Issue 1849: a merge of the base whose only new content is the resolution of its conflicts keeps
//! the earlier passed diff review, as a clean merge of the base does.
//!
//! - The gate: a head whose only commit after the reviewed one is a merge of the base that
//!   resolved a conflict, every other path as git merged it and the conflicted file as git wrote it
//!   outside its conflict markers, is reviewed; the review names the merge as `resolved`.
//! - Anything else is read as before (`review_missing`): another edit in the merge commit, a line
//!   changed outside the conflict markers, a resolved declared test, a commit after the merge.
//! - What the reader alone vouched for is not carried over such a merge: an everyday test edit
//!   found to check the same (Issue 1694), in phase stable or early (Issue 1535), and a
//!   refactor-only claim (Issue 1103). Nor are the person's approvals (`tests_carry`,
//!   `approval_carries`), which keep the strict reading.
//!
//! No daemon: the door is called in this process on the stand-in base; `gh` is a stand-in script.
//! The helpers of the gate are those of `tests/gate_same_checks_1694.rs`, copied.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
/// The base's own change of the line the fix changed: the merge stops on it.
const MAIN: &str = "def add(a, b):\n    return a - b - 0\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";
const ONE: &str = "def test_it():\n    assert True\n";
const TWO: &str = "def test_it():\n    assert 1 == 1\n";
const CLAIM: &str = "the sum is named before it is returned; the result is the same";

/// An existing test the list does not name.
const EVERYDAY: &str = "tests/test_other.py";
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

/// The folder the tests of one process share. The environment is set once.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "knowledge", "gh-answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("gh-answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
        }
        root
    })
}

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("RESOLVED_TEST_CHILD").is_ok() {
        assert_eq!(std::env::var(gate::MODE_ENV).as_deref(), Ok(mode));
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("RESOLVED_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{test} in mode {mode}:\n{text}");
    assert!(text.contains("1 passed"), "{test} did not run:\n{text}");
    false
}

fn git_cmd(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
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
            "-c",
            "merge.conflictStyle=merge",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_files(top: &Path, files: &[(&str, Option<&str>)]) {
    for (path, content) in files {
        let dest = top.join(path);
        match content {
            None => std::fs::remove_file(&dest).unwrap(),
            Some(text) => {
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, text).unwrap();
            }
        }
    }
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
}

impl Case {
    fn new(name: &str) -> Case {
        let root = root();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = root.join("gh-answers").join(name);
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
        };
        c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (EVERYDAY, Some(ONE)),
                (LIST, Some("# safety\n")),
            ],
        );
        let clone = root.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &root.join("repos"),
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
        write_files(&self.origin, files);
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

    /// CI of `sha`, passed or failed.
    fn ci(&self, sha: &str, ok: bool) {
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

    /// PR 7 now stands at `head`.
    fn publish(&self, head: &str) {
        self.git(&["update-ref", "refs/pull/7/head", head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute("UPDATE pr_watches SET head_oid = ?1 WHERE pr = 7", [head])
            .unwrap();
    }

    /// PR 7 at `head`, the branch's commits failing CI but the last, tied to the code task `t1`.
    fn open(&self, head: &str) {
        let base = self.git(&["merge-base", "main", head]);
        let range = format!("{base}..{head}");
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            self.ci(sha, sha == head);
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
                [self.repo.as_str(), head],
            )
            .unwrap();
        drop(w);
        self.publish(head);
    }

    /// The test commit, the fix of `calc.py` and a commit of `files`: PR 7. No review yet.
    fn pull_request(&self, files: &[(&str, Option<&str>)]) -> String {
        self.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
        let head = self.commit("more", files);
        self.open(&head);
        head
    }

    /// A diff review of `head` as the door records one: passed by another model's reader with no
    /// finding, with the keys of `over` in place of those.
    fn review(&self, head: &str, over: Value) {
        let mut result = json!({"verdict": "passed", "kind": "diff", "reader": "codex",
            "round": 1, "allowed": 3, "head": head,
            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        for (k, v) in over.as_object().unwrap() {
            result[k] = v.clone();
        }
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": result}).to_string(),
                ],
            )
            .unwrap();
    }

    /// The base moves by `main` (a commit on `main`); the branch merges it, which stops on a
    /// conflict, writes `resolution` and commits the merge. CI passed at the merge, which PR 7
    /// now stands at. The merge.
    fn resolve(
        &self,
        main: &[(&str, Option<&str>)],
        resolution: &[(&str, Option<&str>)],
    ) -> String {
        self.git(&["checkout", "-q", "main"]);
        self.commit("main moves", main);
        self.git(&["checkout", "-q", "feature"]);
        let out = git_cmd(&self.origin, &["merge", "-q", "--no-edit", "main"]);
        assert!(!out.status.success(), "the merge of the base conflicts");
        write_files(&self.origin, resolution);
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--no-edit"]);
        let head = self.git(&["rev-parse", "HEAD"]);
        assert_eq!(
            self.git(&["rev-list", "--parents", "-n1", &head])
                .split(' ')
                .count(),
            3,
            "a merge commit"
        );
        self.ci(&head, true);
        self.publish(&head);
        head
    }

    /// The base moves in a file the branch leaves alone and the branch merges it cleanly.
    fn clean_merge(&self) -> String {
        self.git(&["checkout", "-q", "main"]);
        self.commit("main moves", &[("README", Some("moved\n"))]);
        self.git(&["checkout", "-q", "feature"]);
        self.git(&["merge", "-q", "--no-ff", "--no-edit", "main"]);
        let head = self.git(&["rev-parse", "HEAD"]);
        self.ci(&head, true);
        self.publish(&head);
        head
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        let tool = key == self.secretary && verb == "merge";
        self.door.handle(Some(key), verb, args, None, tool)
    }

    fn gate(&self, head: &str) -> Value {
        self.call(
            &self.person,
            "gate",
            json!({"repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("gate: {e:?}"))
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

    fn request(&self, head: &str) -> Value {
        self.told_ready(7, head);
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The person sets the project's phase.
    fn set_phase(&self, phase: &str) {
        self.call(
            &self.person,
            "config",
            json!({"action": "set", "key": "phase", "project": self.name, "value": phase}),
        )
        .unwrap_or_else(|e| panic!("config set phase: {e:?}"));
    }

    /// The number of `merge_attempted` events.
    fn attempts(&self) -> i64 {
        let db = Connection::open(&self.db).unwrap();
        db.query_row(
            "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// The gate at `head` refuses with `verdict`, and a request attempts nothing.
    fn assert_refused(&self, head: &str, verdict: &str) -> Value {
        let v = self.gate(head);
        assert_eq!(
            (&v["verdict"], &v["allow"]),
            (&json!(verdict), &json!(false)),
            "{}: {v}",
            self.name
        );
        let r = self.request(head);
        assert_eq!(r["status"], json!("refused"), "{}: {r}", self.name);
        assert_eq!(self.attempts(), 0, "{}: {r}", self.name);
        v
    }

    /// The gate at `head` refuses as `review_missing`, naming `unread` as read by no review.
    fn assert_unread(&self, head: &str, unread: &[&str]) {
        let v = self.assert_refused(head, "review_missing");
        assert_eq!(v["review"]["state"], json!("stale"), "{}: {v}", self.name);
        assert_eq!(v["review"]["unread"], json!(unread), "{}: {v}", self.name);
    }
}

/// g1: the merge that resolved only its conflict keeps the review; the gate allows it and the
/// request is accepted, with no new round and nobody asked.
#[test]
fn a_merge_that_resolves_only_its_conflict_keeps_the_review() {
    if !in_mode(
        "acceptance",
        "a_merge_that_resolves_only_its_conflict_keeps_the_review",
    ) {
        return;
    }
    let c = Case::new("rcone");
    let read = c.pull_request(&[("notes.py", Some("x = 1\n"))]);
    c.review(&read, json!({}));
    let head = c.resolve(&[("calc.py", Some(MAIN))], &[("calc.py", Some(FIXED))]);
    let v = c.gate(&head);
    assert_eq!(
        (&v["verdict"], &v["allow"], &v["warn"]),
        (&json!("passed"), &json!(true), &json!(false)),
        "{v}"
    );
    assert_eq!(v["review"]["state"], json!("passed"), "{v}");
    assert_eq!(v["review"]["reviewed_head"], json!(read), "{v}");
    assert_eq!(v["review"]["resolved"], json!([head]), "{v}");
    assert!(v["review"]["unread"].is_null(), "{v}");
    let r = c.request(&head);
    assert_eq!(r["status"], json!("accepted"), "{r}");
    assert_eq!(c.attempts(), 1, "{r}");
}

/// g2, g3, g4, g8: a head with anything beside the resolution is read as before.
#[test]
fn anything_beside_the_resolution_is_read_as_before() {
    if !in_mode(
        "acceptance",
        "anything_beside_the_resolution_is_read_as_before",
    ) {
        return;
    }
    let notes = [("notes.py", Some("x = 1\n"))];
    // Another file edited in the merge commit.
    let c = Case::new("rcother");
    let read = c.pull_request(&notes);
    c.review(&read, json!({}));
    let head = c.resolve(
        &[("calc.py", Some(MAIN))],
        &[("calc.py", Some(FIXED)), ("notes.py", Some("x = 3\n"))],
    );
    c.assert_unread(&head, &[&head]);
    // A new file added in the merge commit.
    let c = Case::new("rcnew");
    let read = c.pull_request(&notes);
    c.review(&read, json!({}));
    let head = c.resolve(
        &[("calc.py", Some(MAIN))],
        &[("calc.py", Some(FIXED)), ("extra.py", Some("y = 2\n"))],
    );
    c.assert_unread(&head, &[&head]);
    // The conflicted file changed outside its conflict markers too.
    let c = Case::new("rcoutside");
    let read = c.pull_request(&notes);
    c.review(&read, json!({}));
    let head = c.resolve(
        &[("calc.py", Some(MAIN))],
        &[("calc.py", Some("def add(a, b, c=0):\n    return a + b\n"))],
    );
    c.assert_unread(&head, &[&head]);
    // The conflict is in the declared test.
    let c = Case::new("rcdeclared");
    let read = c.pull_request(&notes);
    c.review(&read, json!({}));
    let head = c.resolve(
        &[("tests/test_calc.py", Some("def test_main():\n    pass\n"))],
        &[("tests/test_calc.py", Some(TEST))],
    );
    c.assert_unread(&head, &[&head]);
    // A commit after the merge: only that commit is unread.
    let c = Case::new("rcafter");
    let read = c.pull_request(&notes);
    c.review(&read, json!({}));
    c.resolve(&[("calc.py", Some(MAIN))], &[("calc.py", Some(FIXED))]);
    let head = c.commit("one more", &[("notes.py", Some("x = 2\n"))]);
    c.ci(&head, true);
    c.publish(&head);
    c.assert_unread(&head, &[&head]);
}

/// g5, g9: an everyday test edit the reader found to check the same is not let through over a
/// resolved merge, in phase stable or early: the person is asked, as before.
#[test]
fn a_resolved_carry_lets_no_test_edit_through() {
    if !in_mode("acceptance", "a_resolved_carry_lets_no_test_edit_through") {
        return;
    }
    let c = Case::new("rcsame");
    let read = c.pull_request(&[(EVERYDAY, Some(TWO))]);
    c.review(&read, json!({"same_checks": true}));
    let head = c.resolve(&[("calc.py", Some(MAIN))], &[("calc.py", Some(FIXED))]);
    let v = c.assert_refused(&head, "tests_edited");
    assert_eq!(v["review"]["state"], json!("passed"), "{v}");
    assert!(v["review"]["same_checks"].is_null(), "{v}");
    c.set_phase("early");
    let v = c.assert_refused(&head, "tests_edited");
    assert_eq!(v["review"]["state"], json!("passed"), "{v}");
}

/// g6: a refactor-only claim is not carried over a resolved merge; over a clean one it is.
#[test]
fn a_refactor_claim_is_carried_over_a_clean_merge_only() {
    if !in_mode(
        "acceptance",
        "a_refactor_claim_is_carried_over_a_clean_merge_only",
    ) {
        return;
    }
    let refactored = "def add(a, b):\n    r = a - b\n    return r\n";
    for (name, resolved) in [("rcrefactor", true), ("rcrefactorclean", false)] {
        let c = Case::new(name);
        let read = c.commit(
            &format!("refactor add\n\nRefactor-Only: {CLAIM}"),
            &[("calc.py", Some(refactored))],
        );
        c.open(&read);
        c.review(&read, json!({"refactor_claimed": true}));
        let head = if resolved {
            c.resolve(
                &[("calc.py", Some(MAIN))],
                &[(
                    "calc.py",
                    Some("def add(a, b):\n    r = a - b - 0\n    return r\n"),
                )],
            )
        } else {
            c.clean_merge()
        };
        let v = c.gate(&head);
        assert_eq!(v["review"]["state"], json!("passed"), "{name}: {v}");
        if resolved {
            assert_eq!(v["review"]["resolved"], json!([head]), "{name}: {v}");
            assert!(v["review"]["refactor_claimed"].is_null(), "{name}: {v}");
            c.assert_refused(&head, "no_manifest");
        } else {
            assert_eq!(v["allow"], json!(true), "{name}: {v}");
        }
    }
}

/// The strict reading still lists the resolved merge, and the person's approvals are
/// not carried over it.
#[test]
fn the_strict_reading_and_the_persons_approvals_stay() {
    let c = Case::new("rcdirect");
    let read = c.pull_request(&[("notes.py", Some("x = 1\n"))]);
    let head = c.resolve(&[("calc.py", Some(MAIN))], &[("calc.py", Some(FIXED))]);
    let dir = c.origin.as_path();
    let (all, strict) = gate::after_review(dir, "main", &read, &head).unwrap();
    assert_eq!((all, strict), (vec![head.clone()], vec![head.clone()]));
    assert!(!gate::tests_carry(dir, "main", &read, &head, &[], &[]));
    assert!(!gate::approval_carries(dir, "main", &read, &head));
}
