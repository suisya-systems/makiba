//! Issue 1419: a pull request whose only check path is the acceptance checker
//! (`scripts/acceptance-check.sh`) does not wait for other open test commits (the person's choice,
//! docs/design/merge-order.md section 7). On 2026-12-06 the merge gate held #1376, a change of the
//! checker alone, first for #1415 and then for #1418, which opened in between, and the person
//! merged it in the GitHub web UI. A change that also touches `tools/`, `.github/` or
//! `tests/common/` still waits as before (Issue 331), and a pull request whose only check path is
//! the checker no longer "holds each other" with one that adds another check.
//!
//! The world is that of `tests/merge_order.rs` (its helpers copied here): the door runs in this
//! process on real git repositories, `gh` is a stand-in script, and each mode runs in a child
//! process of this test binary.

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
/// The acceptance checker as the base holds it, and as a pull request changes it.
const CHECKER: &str = "scripts/acceptance-check.sh";
const CHECKER_BASE: &str = "#!/usr/bin/env bash\necho 'ACCEPTANCE: none'\n";
const CHECKER_TIGHTER: &str =
    "#!/usr/bin/env bash\n# refuses a declared path with ..\necho 'ACCEPTANCE: none'\n";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`;
/// `api --paginate <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  echo "pr view $3" >> "$dir/calls"
  cat "$dir/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
echo "api $kind $oid $ep" >> "$dir/calls"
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

/// One repository's world: an origin with a branch per pull request, the project's clone,
/// `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    person: String,
    base: String,
}

impl Case {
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
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (CHECKER, Some(CHECKER_BASE)),
                (
                    "tests/other.py",
                    Some("def test_other():\n    assert True\n"),
                ),
            ],
        );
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

    /// A new branch for PR `pr` from the base, checked out.
    fn branch(&self, pr: i64) {
        self.git(&["checkout", "-q", "-b", &format!("pr{pr}"), &self.base]);
    }

    /// A test commit declaring `declared`, which writes those files.
    fn test_commit(&self, declared: &[&str]) -> String {
        let trailers: Vec<String> = declared
            .iter()
            .map(|d| format!("Acceptance-Test: {d}"))
            .collect();
        let files: Vec<(&str, Option<&str>)> =
            declared.iter().map(|d| (*d, Some("// a test\n"))).collect();
        self.commit(
            &format!("test: failing test\n\n{}", trailers.join("\n")),
            &files,
        )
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

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    fn event(&self, kind: &str, task: Option<&str>, payload: Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: task,
            ..Default::default()
        })
        .unwrap();
    }

    /// CI as the secretary's procedure leaves it: every own commit but the head failed (job
    /// `test`), the head passed; all on base C.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.publish(pr);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            self.answer(
                sha,
                "check-runs",
                &[json!({"app": ACTIONS, "name": "test",
                         "conclusion": if ok { "success" } else { "failure" },
                         "completed_at": T1, "suite": 1})],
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

    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.event(
            "ci_completed",
            None,
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// The run of task `task` in `review`, its pull request `pr` recorded at `head`.
    fn run(&self, task: &str, pr: i64, head: &str) {
        let slug = self.repo.trim_start_matches("o/").to_string();
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &slug,
            title: Some("T"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        drop(w);
        self.event(
            "pr_opened",
            Some(task),
            json!({"repo": self.repo, "pr": pr, "head_oid": head}),
        );
    }

    /// The code task `task` tied by a watch to PR `pr` at `head`, its last diff review passed at
    /// `head` with no blocker.
    fn reviewed(&self, task: &str, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'b', '/nonexistent', 'verified')",
                rusqlite::params![run, format!("{task}-s1")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id(task),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    /// A pull request `pr` ready to merge: a test commit declaring `declared`, then a fix that
    /// changes `calc.py` and `fix_files`; CI and its worker's diff review passed. Its head.
    fn ready(&self, pr: i64, declared: &[&str], fix_files: &[(&str, Option<&str>)]) -> String {
        self.branch(pr);
        self.test_commit(declared);
        let mut files: Vec<(&str, Option<&str>)> = vec![("calc.py", Some(FIXED))];
        files.extend_from_slice(fix_files);
        self.commit("fix", &files);
        let head = self.ci_all(pr);
        let task = format!("t{pr}");
        self.run(&task, pr, &head);
        self.reviewed(&task, pr, &head);
        head
    }

    /// An open pull request `pr` whose branch has a test commit declaring `tests/pr<pr>.rs`,
    /// published and recorded for its task `t<pr>`.
    fn open_pr(&self, pr: i64) {
        self.branch(pr);
        self.test_commit(&[&format!("tests/pr{pr}.rs")]);
        let head = self.publish(pr);
        self.run(&format!("t{pr}"), pr, &head);
    }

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

    fn merge_at(&self, pr: i64, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "merge",
                json!({"repo": self.repo, "pr": pr, "head": head, "method": "squash"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The payload of the newest `acceptance_gate`.
    fn last_gate(&self) -> Value {
        let t: String = Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&t).unwrap()
    }
}

fn reason(v: &Value) -> &str {
    v["reason"].as_str().unwrap_or_default()
}

fn assert_allowed(v: &Value) {
    assert_eq!(v["verdict"], json!("passed"), "{v}");
    assert_eq!(v["allow"], json!(true), "{v}");
}

fn assert_held(v: &Value, names: &[&str]) {
    assert_eq!(v["verdict"], json!("merge_order"), "{v}");
    assert_eq!(v["allow"], json!(false), "{v}");
    for n in names {
        assert!(reason(v).contains(n), "{n:?} not in {v}");
    }
}

// ---- 1: the case of #1376 under acceptance -----------------------------------------------------

#[test]
fn a_change_of_the_checker_alone_does_not_wait_for_open_test_commits() {
    if !in_mode(
        "acceptance",
        "a_change_of_the_checker_alone_does_not_wait_for_open_test_commits",
    ) {
        return;
    }
    let c = Case::new("c1");
    c.open_pr(315);
    c.open_pr(316);
    let head = c.ready(
        330,
        &["tests/pr330.rs"],
        &[(CHECKER, Some(CHECKER_TIGHTER))],
    );

    // An allowed merge request answers `accepted` (the act is sent); its gate row holds the
    // judgment.
    let v = c.merge_at(330, &head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let row = c.last_gate();
    assert_eq!(row["via"], json!("merge"), "{row}");
    assert_eq!(row["allow"], json!(true), "{row}");
    assert_eq!(row["verdict"], json!("passed"), "{row}");
    for n in ["#315", "#316"] {
        assert!(!reason(&row).contains(n), "{n} named: {row}");
    }
    assert!(row.get("merge_order").is_none(), "{row}");
}

// ---- 2: the same under human: no warning ------------------------------------------------------

#[test]
fn under_human_a_change_of_the_checker_alone_is_not_warned_about_open_test_commits() {
    if !in_mode(
        "human",
        "under_human_a_change_of_the_checker_alone_is_not_warned_about_open_test_commits",
    ) {
        return;
    }
    let c = Case::new("c2");
    c.open_pr(315);
    let head = c.ready(
        330,
        &["tests/pr330.rs"],
        &[(CHECKER, Some(CHECKER_TIGHTER))],
    );

    let v = c.gate_at(330, &head);
    assert_eq!(v["allow"], json!(true), "{v}");
    assert_eq!(v["warn"], json!(false), "{v}");
    assert!(!reason(&v).contains("#315"), "{v}");
}

// ---- 3: the checker beside a helper still waits -----------------------------------------------

#[test]
fn a_change_of_the_checker_and_a_helper_still_waits() {
    if !in_mode(
        "acceptance",
        "a_change_of_the_checker_and_a_helper_still_waits",
    ) {
        return;
    }
    let c = Case::new("c3");
    c.open_pr(315);
    c.open_pr(316);
    let head = c.ready(
        330,
        &["tests/pr330.rs", "tests/common/helper.rs"],
        &[(CHECKER, Some(CHECKER_TIGHTER))],
    );

    let v = c.gate_at(330, &head);
    assert_held(&v, &["#315", "#316", CHECKER, "tests/common/helper.rs"]);
}

// ---- 4: no mutual hold with a pull request that changes only the checker ------------------------

#[test]
fn a_change_of_the_checker_alone_does_not_hold_each_other_with_one_that_adds_a_check() {
    if !in_mode(
        "acceptance",
        "a_change_of_the_checker_alone_does_not_hold_each_other_with_one_that_adds_a_check",
    ) {
        return;
    }
    let c = Case::new("c4");
    let h317 = c.ready(
        317,
        &["tests/pr317.rs"],
        &[(CHECKER, Some(CHECKER_TIGHTER))],
    );
    // PR 314, the case of Issue 312: a scan over tests/ and its helper tests/common/makibad.rs.
    let h314 = c.ready(
        314,
        &["tests/knowledge_isolation.rs", "tests/common/makibad.rs"],
        &[],
    );

    let v = c.gate_at(314, &h314);
    assert_held(&v, &["#317"]);
    assert!(!reason(&v).contains("hold each other"), "{v}");
    assert_allowed(&c.gate_at(317, &h317));
}
