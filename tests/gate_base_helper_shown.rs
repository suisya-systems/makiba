//! Issue 739 (the owner's answer: the second example only): a test helper the base changed after
//! the test commit is shown at the gate (Issue 513, `base_helpers`; Issue 1499: shown, not asked)
//! unless the machine showed the declared test, run without the fix with the base's helpers, still
//! failing.
//!
//! The machine is the repository's acceptance check (`.github/acceptance-check` at the base): the
//! base's `scripts/acceptance-check.sh` at the head builds the test commit with the helpers the
//! base changed taken from the base and runs the declared tests there, and prints at column 0
//! either `acceptance-check: base helpers shown failing <base> <path>...` or
//! `acceptance-check: base helpers not shown <base>`. The gate reads that job's log at head.
//!
//! - A record naming the base the gate judges and exactly the helpers the gate reads: the gate
//!   says nothing of them, the `acceptance_gate` payload records the helpers as
//!   `base_helpers_shown` (and no `base_helpers`), and `merge request` lands under `acceptance`
//!   with no pending entry.
//! - Anything else still shows them: no record, a record of `not shown`, a record of another
//!   base, a log that cannot be read, a record naming only some of the helpers, and a record
//!   printed by a test (indented) rather than by the checker.
//!
//! The fixture is that of `tests/gate_helper_change.rs` (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, a stand-in `gh`, the door with the person's and the
//! secretary's keys), with a base naming the acceptance check and a job log at head. The mode is
//! read from makibad's environment, so each case runs in a child process of this test binary.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const T1: &str = "2026-11-30T01:00:00Z";
const STAMP: &str = "2026-11-30T01:04:23.8170690Z";
const ACTIONS: i64 = 15368;
const MERGE_SHA: &str = "abcdefabcdefabcdefabcdefabcdef0123";
/// The id of the acceptance job at head, whose log the gate reads.
const JOB: i64 = 501;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";
const HELPER: &str = "def check(x):\n    assert x\n";
const HELPER_BASE: &str = "def check(x):\n    assert x, 'check'\n";
const OTHER: &str = "def other(x):\n    return x\n";
const OTHER_BASE: &str = "def other(x):\n    return x + 0\n";

/// The stand-in for `gh`: the case's folder is named by the repository in the arguments.
/// `pr view <n>` prints `view.<n>`; a job's log prints `log.<id>` (exit 1 when `log.<id>.fail`
/// exists); the check runs and workflow runs of a commit print `<sha>.check-runs` /
/// `<sha>.runs`; the REST merge prints `put.out`; any other GraphQL call prints `read.json`.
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
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  */actions/jobs/*/logs*) all="$*"; id=${all#*/actions/jobs/}; id=${id%%/*}
    if [ -e "$dir/log.$id.fail" ]; then echo "boom" >&2; exit 1; fi
    if [ -e "$dir/log.$id" ]; then cat "$dir/log.$id"; fi; exit 0 ;;
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
  *"-X PUT"*) cat "$dir/put.out"; exit 0 ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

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

/// One pull request's world: an origin, the project's clone, `state.db` and the door.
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
    /// The base the branch started from.
    base: String,
}

impl Case {
    /// The base holds the bug, two helpers, a workflow and `.github/acceptance-check` naming
    /// `acceptance`; the branch `feature` starts from it with the test commit (declaring
    /// `tests/test_calc.py`) and the fix. The task `t1` is open.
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
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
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
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("tests/common/helper.py", Some(HELPER)),
                ("tests/common/other.py", Some(OTHER)),
                (".github/acceptance-check", Some("acceptance\n")),
                (".github/workflows/ci.yml", Some("name: CI\n")),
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

    /// A landing on the base (`main`) with `files`; the branch stays where it was. Its id.
    fn land_on_base(&self, files: &[(&str, Option<&str>)]) -> String {
        self.git(&["checkout", "-q", "main"]);
        let id = self.commit("a landing", files);
        self.git(&["checkout", "-q", "feature"]);
        id
    }

    /// Publish the branch as PR 7: the test commit failed `test` and `acceptance`, the head passed
    /// both (the acceptance job at head is job `JOB`, whose log is `log` with each line after a
    /// runner timestamp); the worker's diff review passed at the head, a watch ties the task to the
    /// PR, and GitHub reads it open at the head. Its head.
    fn publish(&self, log: &[&str]) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let base_now = self.git(&["rev-parse", "main"]);
        let range = format!("{}..{head}", self.base);
        for (n, sha) in self
            .git(&["rev-list", "--reverse", &range])
            .lines()
            .enumerate()
        {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            let id = if ok { JOB } else { 100 + n as i64 };
            self.answer(
                sha,
                "check-runs",
                &[
                    json!({"app": ACTIONS, "name": "test", "conclusion": conclusion, "completed_at": T1, "suite": 1, "id": id + 1000}),
                    json!({"app": ACTIONS, "name": "acceptance", "conclusion": conclusion, "completed_at": T1, "suite": 1, "id": id}),
                ],
            );
            self.answer(
                sha,
                "runs",
                &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [base_now]})],
            );
            if !ok {
                self.ci("failed", sha);
            }
        }
        let text: String = log.iter().map(|l| format!("{STAMP} {l}\n")).collect();
        std::fs::write(self.gh.join(format!("log.{JOB}")), text).unwrap();
        self.ci("passed", &head);
        self.reviewed(&head);
        let read = json!({"data": {"repository": {"pullRequest": {
            "id": format!("PR_{}", self.name), "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": null,
            "mergeCommit": null, "mergedAt": null,
        }}}});
        std::fs::write(self.gh.join("read.json"), read.to_string()).unwrap();
        let body = json!({"sha": MERGE_SHA, "merged": true});
        std::fs::write(
            self.gh.join("put.out"),
            format!("HTTP/2.0 200 OK\n\n{body}\n"),
        )
        .unwrap();
        head
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    fn ci(&self, status: &str, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                                   "fail_count": 0, "pending_count": 0, "total_checks": 2,
                                   "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// The code task `t1` has a passed diff review of `head`, and a watch ties it to PR 7.
    fn reviewed(&self, head: &str) {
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
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, 7, ?2, ?3)",
            &[&self.repo, &head, &run],
        );
        t(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            &[
                &makiba::spec::worker_agent_id("t1"),
                &json!({"result": answer}).to_string(),
            ],
        );
    }

    /// The door's answer to `gate` for PR 7 at `head`.
    fn gate_at(&self, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": 7, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// The secretary's `merge` request for PR 7 at `head`.
    fn request(&self, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The payloads of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn last_gate(&self) -> Value {
        self.events("acceptance_gate")
            .pop()
            .expect("no acceptance_gate")
    }

    fn pending_merges(&self) -> i64 {
        let db = Connection::open(&self.db).unwrap();
        db.query_row(
            "SELECT count(*) FROM pending WHERE kind = 'merge'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }
}

fn shown(base: &str, paths: &[&str]) -> String {
    format!(
        "acceptance-check: base helpers shown failing {base} {}",
        paths.join(" ")
    )
}

/// The base lands a change of `tests/common/helper.py` after the test commit. Its id.
fn base_changes_the_helper(c: &Case) -> String {
    c.land_on_base(&[("tests/common/helper.py", Some(HELPER_BASE))])
}

/// The gate still shows the base's helpers, and `merge request` lands with nothing asked (Issue
/// 1499).
fn still_shows(c: &Case, head: &str, helpers: &[&str]) {
    let v = c.gate_at(head);
    assert_eq!(v["verdict"], json!("passed"), "{v}");
    assert_eq!(
        (&v["allow"], &v["warn"]),
        (&json!(true), &json!(false)),
        "{v}"
    );
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("test helpers the base changed after the test commit was made"),
        "{v}"
    );
    let e = c.last_gate();
    assert_eq!(e["base_helpers"], json!(helpers), "{e}");
    assert!(e["base_helpers_shown"].is_null(), "{e}");
    let r = c.request(head);
    assert_eq!(r["status"], json!("accepted"), "{r}");
    assert_eq!(c.events("merge_attempted").len(), 1, "{r}");
    assert_eq!(c.pending_merges(), 0, "{r}");
}

#[test]
fn a_base_helper_the_declared_test_was_shown_failing_with_lands_with_no_pending_entry() {
    if !in_mode(
        "acceptance",
        "a_base_helper_the_declared_test_was_shown_failing_with_lands_with_no_pending_entry",
    ) {
        return;
    }
    let c = Case::new("bhshown");
    let base = base_changes_the_helper(&c);
    let head = c.publish(&[
        "acceptance-check: tests/test_calc.py fails at the test commit (expected)",
        &shown(&base, &["tests/common/helper.py"]),
        "acceptance-check: tests/test_calc.py passes at head",
        "ACCEPTANCE: pass",
    ]);
    let v = c.gate_at(&head);
    assert_eq!(
        (&v["verdict"], &v["allow"], &v["warn"]),
        (&json!("passed"), &json!(true), &json!(false)),
        "{v}"
    );
    assert!(
        !v["reason"]
            .as_str()
            .unwrap()
            .contains("test helpers the base changed"),
        "{v}"
    );
    let e = c.last_gate();
    assert_eq!(
        e["base_helpers_shown"],
        json!(["tests/common/helper.py"]),
        "{e}"
    );
    assert!(e["base_helpers"].is_null(), "{e}");
    let r = c.request(&head);
    assert_eq!(r["status"], json!("accepted"), "{r}");
    assert!(r["pending_id"].is_null(), "{r}");
    assert_eq!(c.events("merge_attempted").len(), 1, "{r}");
    assert_eq!(c.pending_merges(), 0, "{r}");
}

#[test]
fn no_record_in_the_acceptance_log_still_shows() {
    if !in_mode("acceptance", "no_record_in_the_acceptance_log_still_shows") {
        return;
    }
    let c = Case::new("bhnorecord");
    base_changes_the_helper(&c);
    let head = c.publish(&["ACCEPTANCE: pass"]);
    still_shows(&c, &head, &["tests/common/helper.py"]);
}

#[test]
fn a_record_of_not_shown_still_shows() {
    if !in_mode("acceptance", "a_record_of_not_shown_still_shows") {
        return;
    }
    let c = Case::new("bhnotshown");
    let base = base_changes_the_helper(&c);
    let head = c.publish(&[
        &format!("acceptance-check: base helpers not shown {base}"),
        "ACCEPTANCE: pass",
    ]);
    still_shows(&c, &head, &["tests/common/helper.py"]);
}

#[test]
fn a_record_of_another_base_still_shows() {
    if !in_mode("acceptance", "a_record_of_another_base_still_shows") {
        return;
    }
    let c = Case::new("bhotherbase");
    base_changes_the_helper(&c);
    let old = c.base.clone();
    let head = c.publish(&[
        &shown(&old, &["tests/common/helper.py"]),
        "ACCEPTANCE: pass",
    ]);
    still_shows(&c, &head, &["tests/common/helper.py"]);
}

#[test]
fn a_log_that_cannot_be_read_still_shows() {
    if !in_mode("acceptance", "a_log_that_cannot_be_read_still_shows") {
        return;
    }
    let c = Case::new("bhnolog");
    let base = base_changes_the_helper(&c);
    let head = c.publish(&[
        &shown(&base, &["tests/common/helper.py"]),
        "ACCEPTANCE: pass",
    ]);
    std::fs::write(c.gh.join(format!("log.{JOB}.fail")), "").unwrap();
    still_shows(&c, &head, &["tests/common/helper.py"]);
}

#[test]
fn a_record_naming_only_some_of_the_helpers_still_shows_for_all() {
    if !in_mode(
        "acceptance",
        "a_record_naming_only_some_of_the_helpers_still_shows_for_all",
    ) {
        return;
    }
    let c = Case::new("bhsome");
    let base = c.land_on_base(&[
        ("tests/common/helper.py", Some(HELPER_BASE)),
        ("tests/common/other.py", Some(OTHER_BASE)),
    ]);
    let head = c.publish(&[
        &shown(&base, &["tests/common/helper.py"]),
        "ACCEPTANCE: pass",
    ]);
    still_shows(
        &c,
        &head,
        &["tests/common/helper.py", "tests/common/other.py"],
    );
}

#[test]
fn a_record_printed_by_a_test_is_not_read() {
    if !in_mode("acceptance", "a_record_printed_by_a_test_is_not_read") {
        return;
    }
    let c = Case::new("bhindented");
    let base = base_changes_the_helper(&c);
    let head = c.publish(&[
        &format!("  {}", shown(&base, &["tests/common/helper.py"])),
        "ACCEPTANCE: pass",
    ]);
    still_shows(&c, &head, &["tests/common/helper.py"]);
}
