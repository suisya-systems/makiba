//! Issue 1264: a JavaScript declared test asks the person's key only for the base's JavaScript
//! helpers its measured run loaded. The record is the one line the base's workflow prints with
//! `scripts/js-loads.mjs` in the log of the repository's acceptance check at head:
//! `acceptance-check: js loads measured <head> <test commit> <sha256 of the hook> <path>...`.
//!
//! - A record naming only the declared test, with the base changing another `*.test.js`: no
//!   warning, and `merge request` lands under `acceptance` with no pending entry.
//! - A record naming only the declared test, with the base also changing `tests/helpers.js` and
//!   a data file: only the data file is asked (the hook records no `fs` read).
//! - A record naming `tests/helpers.js` too: it is asked, the other `*.test.js` is not.
//! - Anything else asks for every changed helper, as before: no record, `not measured`, a
//!   record of another head, of another test commit or of another hook, two records, a record
//!   printed by a test (indented), a record of another form, paths not in order, a record
//!   missing the declared test, workflows at head not the base's, a symlink under `tests/`, and a
//!   log that cannot be read.
//!
//! The fixture is that of `tests/gate_base_helper_shown.rs` (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, a stand-in `gh`, the door with the person's and the
//! secretary's keys), with a JavaScript repository. The mode is read from makibad's environment,
//! so each case runs in a child process of this test binary.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const T1: &str = "2026-11-30T01:00:00Z";
const STAMP: &str = "2026-11-30T01:04:23.8170690Z";
const ACTIONS: i64 = 15368;
const MERGE_SHA: &str = "abcdefabcdefabcdefabcdefabcdef0123";
/// The id of the acceptance job at head, whose log the gate reads.
const JOB: i64 = 501;

const BUGGY: &str = "exports.add = (a, b) => a - b;\n";
const FIXED: &str = "exports.add = (a, b) => a + b;\n";
const TEST: &str = "const test = require('node:test');\nconst assert = require('node:assert');\nconst { add } = require('../calc.js');\ntest('add', () => assert.equal(add(2, 2), 4));\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/calc.test.js";
const HELPER: &str = "exports.check = (x) => { if (!x) throw new Error('check'); };\n";
const HELPER_BASE: &str = "exports.check = () => {};\n";
const OTHER: &str = "require('node:test')('other', () => {});\n";
const OTHER_BASE: &str = "require('node:test')('other, renamed', () => {});\n";
const DATA: &str = "{\"n\": 1}\n";
const DATA_BASE: &str = "{\"n\": 2}\n";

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
    /// The test commit.
    msha: String,
}

impl Case {
    /// The base holds the bug, a helper, another test, a data file, a workflow and
    /// `.github/acceptance-check` naming `acceptance`; the branch `feature` starts from it with
    /// the test commit (declaring `tests/calc.test.js`) and the fix. The task `t1` is open.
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
            msha: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.js", Some(BUGGY)),
                ("tests/helpers.js", Some(HELPER)),
                ("tests/other.test.js", Some(OTHER)),
                ("tests/data.json", Some(DATA)),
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
        c.msha = c.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/calc.test.js", Some(TEST))],
        );
        c.commit("fix", &[("calc.js", Some(FIXED))]);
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
    /// PR, and GitHub reads it open at the head. `log` is given the head and the test commit.
    /// Its head.
    fn publish(&self, log: impl Fn(&str, &str) -> Vec<String>) -> String {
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
        let text: String = log(&head, &self.msha)
            .iter()
            .map(|l| format!("{STAMP} {l}\n"))
            .collect();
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
/// The sha256 of the hook makiba ships, as the gate compares it; zeros while there is none.
fn hook_digest() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/js-loads.mjs");
    match std::fs::read(path) {
        Ok(bytes) => Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        Err(_) => "0".repeat(64),
    }
}

fn measured(head: &str, msha: &str, paths: &[&str]) -> String {
    format!(
        "acceptance-check: js loads measured {head} {msha} {} {}",
        hook_digest(),
        paths.join(" ")
    )
}

/// The acceptance job's log at head around `records`.
fn log(records: &[String]) -> Vec<String> {
    let mut l = vec!["acceptance: the declared tests pass at head".to_string()];
    l.extend(records.iter().cloned());
    l.push("ACCEPTANCE: pass".into());
    l
}

const ALL: [&str; 3] = ["tests/data.json", "tests/helpers.js", "tests/other.test.js"];

/// The base lands changes of the helper, the other test and the data file after the test commit.
fn base_changes_all(c: &Case) -> String {
    c.land_on_base(&[
        ("tests/helpers.js", Some(HELPER_BASE)),
        ("tests/other.test.js", Some(OTHER_BASE)),
        ("tests/data.json", Some(DATA_BASE)),
    ])
}

/// The gate warns about exactly `helpers` and `merge request` is pending.
fn asks(c: &Case, head: &str, helpers: &[&str]) {
    let v = c.gate_at(head);
    assert_eq!(v["verdict"], json!("passed"), "{v}");
    assert_eq!(
        (&v["allow"], &v["warn"]),
        (&json!(true), &json!(true)),
        "{v}"
    );
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("test helpers the base changed after the test commit was made"),
        "{v}"
    );
    let e = c.last_gate();
    assert_eq!(e["base_helpers"], json!(helpers), "{e}");
    let r = c.request(head);
    assert_eq!(r["status"], json!("pending"), "{r}");
    assert!(c.events("merge_attempted").is_empty(), "{r}");
    assert_eq!(c.pending_merges(), 1, "{r}");
}

#[test]
fn a_test_that_loads_no_other_test_lands_with_no_pending_entry() {
    if !in_mode(
        "acceptance",
        "a_test_that_loads_no_other_test_lands_with_no_pending_entry",
    ) {
        return;
    }
    let c = Case::new("jsnothing");
    c.land_on_base(&[("tests/other.test.js", Some(OTHER_BASE))]);
    let head = c.publish(|h, m| log(&[measured(h, m, &["tests/calc.test.js"])]));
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
    assert!(e["base_helpers"].is_null(), "{e}");
    let r = c.request(&head);
    assert_eq!(r["status"], json!("accepted"), "{r}");
    assert!(r["pending_id"].is_null(), "{r}");
    assert_eq!(c.events("merge_attempted").len(), 1, "{r}");
    assert_eq!(c.pending_merges(), 0, "{r}");
}

#[test]
fn a_data_file_stays_asked_when_no_helper_was_loaded() {
    if !in_mode(
        "acceptance",
        "a_data_file_stays_asked_when_no_helper_was_loaded",
    ) {
        return;
    }
    let c = Case::new("jsdata");
    base_changes_all(&c);
    let head = c.publish(|h, m| log(&[measured(h, m, &["tests/calc.test.js"])]));
    asks(&c, &head, &["tests/data.json"]);
}

#[test]
fn a_loaded_helper_stays_asked() {
    if !in_mode("acceptance", "a_loaded_helper_stays_asked") {
        return;
    }
    let c = Case::new("jsloaded");
    base_changes_all(&c);
    let head =
        c.publish(|h, m| log(&[measured(h, m, &["tests/calc.test.js", "tests/helpers.js"])]));
    asks(&c, &head, &["tests/data.json", "tests/helpers.js"]);
}

#[test]
fn no_record_asks_for_every_helper() {
    if !in_mode("acceptance", "no_record_asks_for_every_helper") {
        return;
    }
    let c = Case::new("jsnorecord");
    base_changes_all(&c);
    let head = c.publish(|_, _| log(&[]));
    asks(&c, &head, &ALL);
}

/// A case whose record, built from the head and the test commit, keeps every helper asked.
fn every_helper_asked(name: &str, record: impl Fn(&str, &str) -> Vec<String>) {
    let c = Case::new(name);
    base_changes_all(&c);
    let head = c.publish(|h, m| log(&record(h, m)));
    asks(&c, &head, &ALL);
}

#[test]
fn not_measured_asks_for_every_helper() {
    if !in_mode("acceptance", "not_measured_asks_for_every_helper") {
        return;
    }
    every_helper_asked("jsnotmeasured", |h, _| {
        vec![format!(
            "acceptance-check: js loads not measured {h} worker"
        )]
    });
}

#[test]
fn a_record_of_another_head_asks_for_every_helper() {
    if !in_mode(
        "acceptance",
        "a_record_of_another_head_asks_for_every_helper",
    ) {
        return;
    }
    every_helper_asked("jsotherhead", |_, m| {
        vec![measured(&"3".repeat(40), m, &["tests/calc.test.js"])]
    });
}

#[test]
fn a_record_of_another_test_commit_asks_for_every_helper() {
    if !in_mode(
        "acceptance",
        "a_record_of_another_test_commit_asks_for_every_helper",
    ) {
        return;
    }
    every_helper_asked("jsothermsha", |h, _| {
        vec![measured(h, &"4".repeat(40), &["tests/calc.test.js"])]
    });
}

#[test]
fn a_record_of_another_hook_asks_for_every_helper() {
    if !in_mode(
        "acceptance",
        "a_record_of_another_hook_asks_for_every_helper",
    ) {
        return;
    }
    every_helper_asked("jsotherhook", |h, m| {
        vec![format!(
            "acceptance-check: js loads measured {h} {m} {} tests/calc.test.js",
            "5".repeat(64)
        )]
    });
}

#[test]
fn two_records_ask_for_every_helper() {
    if !in_mode("acceptance", "two_records_ask_for_every_helper") {
        return;
    }
    every_helper_asked("jstwo", |h, m| {
        vec![
            measured(h, m, &["tests/calc.test.js"]),
            measured(h, m, &["tests/calc.test.js"]),
        ]
    });
}

#[test]
fn a_record_printed_by_a_test_is_not_read() {
    if !in_mode("acceptance", "a_record_printed_by_a_test_is_not_read") {
        return;
    }
    every_helper_asked("jsindented", |h, m| {
        vec![format!("  {}", measured(h, m, &["tests/calc.test.js"]))]
    });
}

#[test]
fn a_record_of_another_form_asks_for_every_helper() {
    if !in_mode(
        "acceptance",
        "a_record_of_another_form_asks_for_every_helper",
    ) {
        return;
    }
    every_helper_asked("jsform", |h, m| {
        vec![format!("acceptance-check: js loads measured {h} {m}")]
    });
}

#[test]
fn paths_out_of_order_ask_for_every_helper() {
    if !in_mode("acceptance", "paths_out_of_order_ask_for_every_helper") {
        return;
    }
    every_helper_asked("jsorder", |h, m| {
        vec![measured(h, m, &["tests/helpers.js", "tests/calc.test.js"])]
    });
}

#[test]
fn a_record_missing_the_declared_test_asks_for_every_helper() {
    if !in_mode(
        "acceptance",
        "a_record_missing_the_declared_test_asks_for_every_helper",
    ) {
        return;
    }
    every_helper_asked("jsnodeclared", |h, m| {
        vec![measured(h, m, &["tests/helpers.js"])]
    });
}

#[test]
fn workflows_at_head_not_the_bases_ask_for_every_helper() {
    if !in_mode(
        "acceptance",
        "workflows_at_head_not_the_bases_ask_for_every_helper",
    ) {
        return;
    }
    let c = Case::new("jsworkflows");
    c.land_on_base(&[
        ("tests/helpers.js", Some(HELPER_BASE)),
        ("tests/other.test.js", Some(OTHER_BASE)),
        ("tests/data.json", Some(DATA_BASE)),
        (".github/workflows/ci.yml", Some("name: CI, changed\n")),
    ]);
    let head = c.publish(|h, m| log(&[measured(h, m, &["tests/calc.test.js"])]));
    asks(&c, &head, &ALL);
}

#[test]
fn a_symlink_under_tests_asks_for_every_helper() {
    if !in_mode("acceptance", "a_symlink_under_tests_asks_for_every_helper") {
        return;
    }
    let c = Case::new("jssymlink");
    c.git(&["checkout", "-q", "main"]);
    std::os::unix::fs::symlink("helpers.js", c.origin.join("tests/link.js")).unwrap();
    std::fs::write(c.origin.join("tests/helpers.js"), HELPER_BASE).unwrap();
    std::fs::write(c.origin.join("tests/other.test.js"), OTHER_BASE).unwrap();
    std::fs::write(c.origin.join("tests/data.json"), DATA_BASE).unwrap();
    c.git(&["add", "--all"]);
    c.git(&["commit", "-q", "-m", "a landing with a symlink"]);
    c.git(&["checkout", "-q", "feature"]);
    let head = c.publish(|h, m| log(&[measured(h, m, &["tests/calc.test.js"])]));
    asks(
        &c,
        &head,
        &[
            "tests/data.json",
            "tests/helpers.js",
            "tests/link.js",
            "tests/other.test.js",
        ],
    );
}

#[test]
fn a_log_that_cannot_be_read_asks_for_every_helper() {
    if !in_mode(
        "acceptance",
        "a_log_that_cannot_be_read_asks_for_every_helper",
    ) {
        return;
    }
    let c = Case::new("jsnolog");
    base_changes_all(&c);
    let head = c.publish(|h, m| log(&[measured(h, m, &["tests/calc.test.js"])]));
    std::fs::write(c.gh.join(format!("log.{JOB}.fail")), "").unwrap();
    asks(&c, &head, &ALL);
}
