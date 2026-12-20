//! Issue 2401: the merge gate shows the build manifests a test commit declares
//! (`Acceptance-Build: <path>`) and does not hold the landing for them (the person's option B).
//!
//! - Under `merge_approval_mode` `acceptance`, a pull request whose test commit changes its
//!   Cargo.toml and Cargo.lock and declares both, whose CI failed at the test commit and passed at
//!   head and whose diff review passed, is allowed with no warning; the answer's reason names the
//!   declaration and both paths, and the `acceptance_gate` event holds them as `build_declared`.
//! - A pull request whose commit after the test commit declares `Acceptance-Build` is refused,
//!   naming that commit.
//! - Shown only once judged: a pull request whose test commit declares a Cargo.lock it leaves
//!   unchanged is refused by the acceptance check's rule 2, and neither its reason nor its event
//!   carries the declaration as shown.
//!
//! The fixture is that of `tests/gate_helper_change.rs`, copied (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, a stand-in `gh`, the door with the person's key; the
//! mode is read from makibad's environment, so each case runs in a child process of this test
//! binary).

// Some copied helpers are not used here.
#![allow(dead_code)]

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

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
const MERGE_SHA: &str = "abcdefabcdefabcdefabcdefabcdef0123";

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const CARGO_TOML: &str = "[package]\nname = \"a\"\nversion = \"0.1.0\"\n";
const CARGO_TOML_DEV: &str =
    "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dev-dependencies]\nproptest = \"1\"\n";
const CARGO_LOCK: &str = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n";
const CARGO_LOCK_DEV: &str = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\ndependencies = [\n \"proptest\",\n]\n\n[[package]]\nname = \"proptest\"\nversion = \"1.5.0\"\n";

/// The trailers of a test commit that declares its test and both manifests.
const BOTH: &str = "\n\nAcceptance-Test: tests/test_calc.py\nAcceptance-Build: Cargo.toml\nAcceptance-Build: Cargo.lock";

/// The stand-in for `gh` (as `tests/gate_helper_change.rs`).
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

/// The stand-in's folder and the repositories folder, set once.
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
    person: String,
    /// The base the branch started from.
    base: String,
}

impl Case {
    /// The base holds the bug and a crate's manifests; the branch `feature` starts from it. The
    /// task `t1` is open.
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
            person,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("Cargo.toml", Some(CARGO_TOML)),
                ("Cargo.lock", Some(CARGO_LOCK)),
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

    /// Publish the branch as PR 7: every commit of the PR but its head failed the job `test`, the
    /// head passed it, all on base C; the worker's diff review passed at the head, a watch ties
    /// the task to the PR, and GitHub reads it open at the head. Its head.
    fn publish(&self) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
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
                self.ci("failed", sha);
            }
        }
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
                                   "fail_count": 0, "pending_count": 0, "total_checks": 1,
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

    fn last_gate(&self) -> Value {
        let db = Connection::open(&self.db).unwrap();
        let text: String = db
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("no acceptance_gate");
        serde_json::from_str(&text).unwrap()
    }
}

fn reason(v: &Value) -> &str {
    v["reason"].as_str().unwrap()
}

#[test]
fn declared_manifests_are_shown_and_hold_nothing() {
    if !in_mode(
        "acceptance",
        "declared_manifests_are_shown_and_hold_nothing",
    ) {
        return;
    }
    let c = Case::new("bdshown");
    c.commit(
        &format!("test: failing test{BOTH}"),
        &[
            ("tests/test_calc.py", Some(TEST)),
            ("Cargo.toml", Some(CARGO_TOML_DEV)),
            ("Cargo.lock", Some(CARGO_LOCK_DEV)),
        ],
    );
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    let head = c.publish();
    let v = c.gate_at(&head);
    assert_eq!(v["verdict"], json!("passed"), "{v}");
    assert_eq!(v["allow"], json!(true), "{v}");
    assert_ne!(
        v["warn"],
        json!(true),
        "the declaration holds the landing: {v}"
    );
    assert!(
        reason(&v).contains(
            "the test commit changes build manifests it declares (Acceptance-Build): Cargo.toml, Cargo.lock"
        ),
        "{v}"
    );
    let event = c.last_gate();
    assert_eq!(
        event["build_declared"],
        json!(["Cargo.toml", "Cargo.lock"]),
        "{event}"
    );
}

#[test]
fn a_build_declaration_after_the_test_commit_is_refused() {
    if !in_mode(
        "acceptance",
        "a_build_declaration_after_the_test_commit_is_refused",
    ) {
        return;
    }
    let c = Case::new("bdlater");
    c.commit(
        "test: failing test\n\nAcceptance-Test: tests/test_calc.py",
        &[("tests/test_calc.py", Some(TEST))],
    );
    let later = c.commit(
        "fix\n\nAcceptance-Build: Cargo.toml",
        &[
            ("calc.py", Some(FIXED)),
            ("Cargo.toml", Some(CARGO_TOML_DEV)),
        ],
    );
    let head = c.publish();
    let v = c.gate_at(&head);
    assert_eq!(v["allow"], json!(false), "{v}");
    assert!(
        reason(&v).contains(&format!(
            "commit {} declares Acceptance-Build but is not the test commit",
            &later[..12]
        )),
        "{v}"
    );
    assert!(c.last_gate()["build_declared"].is_null());
}

#[test]
fn an_unjudged_declaration_is_not_shown() {
    if !in_mode("acceptance", "an_unjudged_declaration_is_not_shown") {
        return;
    }
    let c = Case::new("bdunchanged");
    c.commit(
        &format!("test: failing test{BOTH}"),
        &[
            ("tests/test_calc.py", Some(TEST)),
            ("Cargo.toml", Some(CARGO_TOML_DEV)),
        ],
    );
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    let head = c.publish();
    let v = c.gate_at(&head);
    assert_eq!(v["allow"], json!(false), "{v}");
    assert!(reason(&v).contains("Cargo.lock"), "{v}");
    assert!(
        !reason(&v).contains("build manifests it declares"),
        "an unjudged declaration is shown: {v}"
    );
    assert!(c.last_gate()["build_declared"].is_null());
}
