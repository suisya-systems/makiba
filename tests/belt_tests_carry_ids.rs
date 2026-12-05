//! Issue 693 (follow-up of Issue 663): the carry of an answered `tests` stop compares the Issue 513
//! warning lines word for word, and each line names the object ids of its paths. Here the base
//! changes a helper already listed in `base_helpers` again and the branch takes the base in with a
//! clean merge: the same paths, the same number of lines, only the base's object id differs. The
//! stop is asked again. A comparison of the paths only, or of the number of lines only, would carry
//! it (`tests/belt_tests_carry.rs` changes the number of lines, so it cannot tell).
//!
//! The helpers are those of `tests/belt_tests_carry.rs`, copied and trimmed (that file keeps its
//! own).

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

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";
const OTHER_EDITED: &str = "def test_other():\n    assert 1 == 1\n";
/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`. Every call is logged in `calls`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  echo "pr view $3" >> "$dir/calls"
  if [ -e "$dir/fail" ]; then echo "no auth" >&2; exit 1; fi
  cat "$dir/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
echo "api $kind $oid $ep" >> "$dir/calls"
if [ -e "$dir/fail" ] || [ -e "$dir/fail-api" ]; then echo "boom" >&2; exit 1; fi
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
    /// The person's key: the gate is the person's verb (Issue 433 retired the gate key).
    person: String,
    base: String,
}

impl Case {
    /// A case whose base holds the bug, a pyproject, a workflow and another test.
    fn new(name: &str) -> Case {
        let files: &[(&str, Option<&str>)] = &[
            ("calc.py", Some(BUGGY)),
            ("pyproject.toml", Some("[project]\nname = 'x'\n")),
            (".github/workflows/ci.yml", Some("on: push\n")),
            (
                "tests/other.py",
                Some("def test_other():\n    assert True\n"),
            ),
            (
                "tests/test_other.py",
                Some("def test_other():\n    assert True\n"),
            ),
        ];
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
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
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
        c.base = c.commit("base", files);
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        git_in(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("https://github.com/o/{name}"),
            ],
        );
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &format!("https://github.com/o/{name}"),
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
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
        self.head()
    }

    /// The test commit and the fix.
    fn land(&self) {
        self.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
    }

    /// Publish HEAD as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64) -> String {
        let head = self.head();
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        head
    }

    /// The stand-in's answer of one `gh api` call at `sha`: the lines `--jq` would print.
    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// A `ci_completed` row, written while no makibad runs.
    fn ci(&self, pr: i64, status: &str, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                                   "fail_count": 0, "pending_count": 0, "total_checks": 1,
                                   "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// CI as the secretary's procedure leaves it: every commit of the PR but its head was pushed
    /// and failed (the job `test` failed there), the head passed; all on base C.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.publish(pr);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let run = json!({"app": ACTIONS, "name": "test",
                             "conclusion": if ok { "success" } else { "failure" },
                             "completed_at": T1, "suite": 1});
            self.answer(sha, "check-runs", &[run]);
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

    /// The door's answer to `gate` for PR `pr` at `head`, asked with the person's key.
    fn gate_at(&self, pr: i64, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": pr, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// The payloads of `acceptance_gate`, oldest first.
    fn gate_events(&self) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = 'acceptance_gate' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// Task `t1` is launched as a code task, and a watch ties it to PR `pr` at `head`.
    fn tie(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [run],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
    }

    /// A clean diff review of `head` the worker of `t1` ran, recorded as the door records it.
    fn clean_review(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 1, "minor": 0}, "reason": null});
        w.conn()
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
        let id = w.conn().last_insert_rowid();
        w.conn()
            .execute("UPDATE runs SET range_id = ?1 WHERE task_id = 't1'", [id])
            .unwrap();
    }

    /// The stops `makibad` wrote: (line, status, pending id).
    fn stops(&self) -> Vec<(String, String, i64)> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT json_extract(context_json, '$.stop_line'), status, id FROM pending
                 WHERE json_extract(context_json, '$.by') = 'makibad' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The person answers pending entry `id` through the door.
    fn answer_yes(&self, id: i64) {
        self.door
            .handle(
                Some(&self.person),
                "answer",
                json!({"id": id, "answer": "yes"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("answer: {e:?}"));
    }

    /// `head` is recorded as PR 7's head, as a `pr pushed` leaves the watch.
    fn record(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute("UPDATE pr_watches SET head_oid = ?1 WHERE pr = 7", [head])
            .unwrap();
    }

    /// Publish HEAD as PR 7 with passed CI, record it, and ask the gate.
    fn gate_new_head(&self) -> (String, Value) {
        let head = self.ci_all(7);
        self.record(&head);
        let v = self.gate_at(7, &head);
        (head, v)
    }

    /// The context of pending entry `id`.
    fn context(&self, id: i64) -> Value {
        let db = Connection::open(&self.db).unwrap();
        let text: String = db
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// The Issue 513 lines a stop asked (`helpers` of its context).
    fn helper_lines(&self, id: i64) -> Vec<String> {
        let ctx = self.context(id);
        let lines = ctx["helpers"].as_array().unwrap_or_else(|| panic!("{ctx}"));
        lines
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect()
    }

    /// The base moves to a commit of `files` on main; the branch takes it in with git's own clean
    /// merge, checked to be one.
    fn move_and_merge(&mut self, files: &[(&str, Option<&str>)]) {
        self.git(&["checkout", "-q", "main"]);
        self.base = self.commit("base moves", files);
        self.git(&["checkout", "-q", "feature"]);
        self.git(&[M, "-q", "--no-edit", "main"]);
        let tree_cmd = format!("{M}-tree");
        let made = self.git(&[&tree_cmd, "--write-tree", "HEAD^1", "HEAD^2"]);
        assert_eq!(
            made.lines().next().unwrap(),
            self.git(&["rev-parse", "HEAD^{tree}"]),
            "a clean merge"
        );
    }
}

/// The text of a `base_helpers` line before its first object id, and the ids it names.
fn path_and_ids(line: &str) -> (&str, &str) {
    line.split_once(" (")
        .unwrap_or_else(|| panic!("a line with object ids: {line}"))
}

#[test]
fn a_base_helper_whose_object_id_alone_changes_is_asked_again() {
    if !in_mode(
        "acceptance",
        "a_base_helper_whose_object_id_alone_changes_is_asked_again",
    ) {
        return;
    }
    // A test-first pull request that also edits `tests/test_other.py`, a test of the base it does
    // not declare; the base then adds a helper and the branch takes it in.
    let mut c = Case::new("tcids");
    c.land();
    c.commit(
        "touch another test",
        &[("tests/test_other.py", Some(OTHER_EDITED))],
    );
    c.move_and_merge(&[("tests/data.txt", Some("x\n"))]);
    let h1 = c.ci_all(7);
    c.tie(7, &h1);
    c.clean_review(&h1);
    c.in_range("acceptance");
    let v = c.gate_at(7, &h1);
    let stops = c.stops();
    assert_eq!(stops.len(), 1, "{stops:?} {v}");
    assert_eq!(
        (stops[0].0.as_str(), stops[0].1.as_str()),
        ("tests", "escalated"),
        "{v}"
    );
    let s = stops[0].2;
    // The one Issue 513 line asked is the base's helper, with the base's object id of it.
    let approved = c.helper_lines(s);
    let id1 = c.git(&["rev-parse", "main:tests/data.txt"]);
    assert_eq!(approved.len(), 1, "{approved:?}");
    assert!(
        approved[0].starts_with("test helpers the base changed after the test commit was made")
            && approved[0].contains(&format!(
                "tests/data.txt (test commit's parent none, base {id1})"
            )),
        "{approved:?}"
    );
    c.answer_yes(s);
    assert_eq!(c.stops()[0].1, "answered");

    // The control: a base move that leaves the helper alone carries the approval.
    c.move_and_merge(&[("README", Some("x\n"))]);
    let (_, v) = c.gate_new_head();
    assert_eq!(
        (&v["verdict"], &v["allow"], &v["pending_id"]),
        (&json!("passed"), &json!(true), &json!(s)),
        "{v}"
    );
    assert_eq!(c.stops().len(), 1, "{:?}", c.stops());
    let e = c.gate_events().pop().unwrap();
    assert_eq!(
        e["tests_approved"],
        json!({"pending_id": s, "head": h1}),
        "{e}"
    );

    // The base changes the same helper again: same path, same number of lines, another id.
    c.move_and_merge(&[("tests/data.txt", Some("y\n"))]);
    let (h3, v) = c.gate_new_head();
    assert_eq!(v["verdict"], json!("tests_edited"), "{v}");
    let stops = c.stops();
    assert_eq!(stops.len(), 2, "{stops:?} {v}");
    assert_eq!(
        (stops[1].0.as_str(), stops[1].1.as_str()),
        ("tests", "escalated"),
        "{v}"
    );
    assert_eq!(v["pending_id"], json!(stops[1].2), "{v}");
    assert_eq!(c.context(stops[1].2)["head"], json!(h3));
    let e = c.gate_events().pop().unwrap();
    assert!(e["tests_approved"].is_null(), "{e}");
    // What the new stop asks differs from what was approved in the object id alone.
    let asked = c.helper_lines(stops[1].2);
    let id3 = c.git(&["rev-parse", "main:tests/data.txt"]);
    assert_ne!(id1, id3);
    assert_eq!(asked.len(), approved.len(), "{asked:?} {approved:?}");
    assert_eq!(
        asked.iter().map(|l| path_and_ids(l).0).collect::<Vec<_>>(),
        approved
            .iter()
            .map(|l| path_and_ids(l).0)
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        asked[0],
        approved[0].replace(&id1, &id3),
        "{asked:?} {approved:?}"
    );
    assert_ne!(asked, approved);
}
