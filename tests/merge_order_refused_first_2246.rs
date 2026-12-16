//! Issue 2246: a pull request that changes a check path (`.github/trust-paths`) because the push of
//! another branch was refused for that path after its test commit (Issue 1436: "any other such
//! change lands first in a pull request of its own, before the test commit") is not ordered after
//! that very branch's pull request. On 2026-12-16 the merge gate put #2244 (`.github/trust-paths`
//! alone) after #2242 (its test commit alone), while #2242 could only pass once #2244 was on main.
//!
//! The push records each such refusal as `check_change_first` (task, head, test commit, refused
//! paths). The merge order (Issue 331) leaves an open pull request B out of what a check-adding
//! pull request A waits for only when all of these hold: B's branch has such a record whose test
//! commit is B's test commit M; the record's paths meet A's own check paths; no commit after M is
//! not a merge; each merge after M is git's own clean merge of the base; and B's net change is M's
//! own. Otherwise B holds A as before (Issue 331).
//!
//! The world is that of `tests/merge_order_checker_only.rs` (its helpers copied here): the door
//! runs in this process on real git repositories, `gh` is a stand-in script, and each case runs in
//! a child process of this test binary under `acceptance`. A is a pull request with no test commit
//! that changes `.github/trust-paths` alone, as #2244 did; the record is written into state.db as
//! the push writes it. What A waits for is read from the gate's recorded `merge_order.waits_for`,
//! the list the hand-merge request's "Not before" lines and auto-merge's wait are made from.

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
const CHECKER: &str = "scripts/acceptance-check.sh";
const CHECKER_BASE: &str = "#!/usr/bin/env bash\necho 'ACCEPTANCE: none'\n";
/// The trust list, the path #2244 changed.
const TRUST: &str = ".github/trust-paths";
/// A, the check-adding pull request.
const A: i64 = 400;
/// B, the open pull request whose push was refused for the trust list.
const B: i64 = 401;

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
                (TRUST, Some("scripts/\n")),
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

    /// A new branch for PR `pr` from the first base commit, checked out.
    fn branch(&self, pr: i64) {
        self.git(&["checkout", "-q", "-b", &format!("pr{pr}"), &self.base]);
    }

    /// B's branch with its test commit M alone, declaring `tests/pr<B>.rs`, checked out. M.
    fn b_at_m(&self) -> String {
        self.branch(B);
        let declared = format!("tests/pr{B}.rs");
        self.commit(
            &format!("test: failing test\n\nAcceptance-Test: {declared}"),
            &[(&declared, Some("// a test\n"))],
        )
    }

    /// The base branch `main` moves by a commit that writes `file`; B's branch is checked out
    /// again.
    fn base_moves(&self, file: &str) {
        self.git(&["checkout", "-q", "main"]);
        self.commit("base moves", &[(file, Some("more\n"))]);
        self.git(&["checkout", "-q", &format!("pr{B}")]);
    }

    /// A merge of `main` into B's branch, with `files` written into the merge commit itself.
    fn merge_base(&self, files: &[(&str, Option<&str>)]) -> String {
        self.git(&["merge", "-q", "--no-ff", "--no-commit", "main"]);
        self.commit("merge main", files)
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

    /// B published at its branch's head and recorded for its task `t<B>`.
    fn open_b(&self) -> String {
        let head = self.publish(B);
        self.run(&format!("t{B}"), B, &head);
        head
    }

    /// The push's record (Issue 2246) on B's task: its push of `head` was refused after test
    /// commit `m` for `paths`.
    fn refused_first(&self, head: &str, m: &str, paths: &[&str]) {
        let task = format!("t{B}");
        self.event(
            "check_change_first",
            Some(&task),
            json!({"task_id": task, "head": head, "test_commit": m, "paths": paths}),
        );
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

    /// A, as #2244: no test commit, one commit that changes the trust list alone; CI and its
    /// worker's diff review passed. Its head.
    fn check_pr(&self) -> String {
        self.branch(A);
        self.commit("the trust list first", &[(TRUST, Some("scripts/\nsrc/\n"))]);
        let head = self.ci_all(A);
        let task = format!("t{A}");
        self.run(&task, A, &head);
        self.reviewed(&task, A, &head);
        head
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

    /// The gate's record for A at its head.
    fn judge_a(&self) -> Value {
        let head = self.check_pr();
        self.gate_at(A, &head);
        let row = self.last_gate();
        assert_eq!(row["pr"], json!(A), "{row}");
        row
    }
}

/// The pull requests the gate's record says A waits for.
fn waits_for(row: &Value) -> Vec<i64> {
    row["merge_order"]["waits_for"]
        .as_array()
        .map(|l| l.iter().filter_map(|w| w["pr"].as_i64()).collect())
        .unwrap_or_default()
}

/// A waits for B, as Issue 331 has it.
fn assert_waits_for_b(row: &Value) {
    assert_eq!(waits_for(row), vec![B], "A waits for B: {row}");
    assert!(
        row["merge_order_sent_first"].is_null(),
        "no pull request is named as sent first: {row}"
    );
}

/// A does not wait for B, and the record names B as the pull request the change was sent first
/// for.
fn assert_b_left_out(row: &Value) {
    assert!(!waits_for(row).contains(&B), "A does not wait for B: {row}");
    assert!(
        !row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains(&format!("#{B}")),
        "the reason does not name #{B}: {row}"
    );
    assert_eq!(
        row["merge_order_sent_first"],
        json!([B]),
        "the record names B: {row}"
    );
}

// ---- a: the case of #2244 and #2242 ------------------------------------------------------------

#[test]
fn a_check_change_sent_first_does_not_wait_for_the_test_commit_that_sent_it() {
    if !in_mode(
        "acceptance",
        "a_check_change_sent_first_does_not_wait_for_the_test_commit_that_sent_it",
    ) {
        return;
    }
    let c = Case::new("s1");
    let m = c.b_at_m();
    c.open_b();
    c.refused_first("ffffffffffffffffffffffffffffffffffffffff", &m, &[TRUST]);
    assert_b_left_out(&c.judge_a());
}

// ---- b to e: the record does not fit, so Issue 331 holds ----------------------------------------

#[test]
fn without_a_record_the_check_change_waits_as_before() {
    if !in_mode(
        "acceptance",
        "without_a_record_the_check_change_waits_as_before",
    ) {
        return;
    }
    let c = Case::new("s2");
    c.b_at_m();
    c.open_b();
    assert_waits_for_b(&c.judge_a());
}

#[test]
fn a_commit_after_the_test_commit_holds() {
    if !in_mode("acceptance", "a_commit_after_the_test_commit_holds") {
        return;
    }
    let c = Case::new("s3");
    let m = c.b_at_m();
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    c.open_b();
    c.refused_first(&c.head(), &m, &[TRUST]);
    assert_waits_for_b(&c.judge_a());
}

#[test]
fn a_record_of_other_paths_holds() {
    if !in_mode("acceptance", "a_record_of_other_paths_holds") {
        return;
    }
    let c = Case::new("s4");
    let m = c.b_at_m();
    c.open_b();
    c.refused_first(&m, &m, &[".github/other"]);
    assert_waits_for_b(&c.judge_a());
}

#[test]
fn a_record_of_an_older_test_commit_holds() {
    if !in_mode("acceptance", "a_record_of_an_older_test_commit_holds") {
        return;
    }
    let c = Case::new("s5");
    c.b_at_m();
    c.open_b();
    c.refused_first(&c.base, &c.base, &[TRUST]);
    assert_waits_for_b(&c.judge_a());
}

// ---- f to j: what came after the test commit ---------------------------------------------------

#[test]
fn a_merge_of_the_base_with_a_change_of_its_own_holds() {
    if !in_mode(
        "acceptance",
        "a_merge_of_the_base_with_a_change_of_its_own_holds",
    ) {
        return;
    }
    let c = Case::new("s6");
    let m = c.b_at_m();
    c.base_moves("docs.txt");
    c.merge_base(&[("calc.py", Some(FIXED))]);
    c.open_b();
    c.refused_first(&c.head(), &m, &[TRUST]);
    assert_waits_for_b(&c.judge_a());
}

#[test]
fn a_plain_merge_of_the_base_is_left_out() {
    if !in_mode("acceptance", "a_plain_merge_of_the_base_is_left_out") {
        return;
    }
    let c = Case::new("s7");
    let m = c.b_at_m();
    c.base_moves("docs.txt");
    c.merge_base(&[]);
    c.open_b();
    c.refused_first(&c.head(), &m, &[TRUST]);
    assert_b_left_out(&c.judge_a());
}

#[test]
fn an_empty_commit_after_the_test_commit_holds() {
    if !in_mode("acceptance", "an_empty_commit_after_the_test_commit_holds") {
        return;
    }
    let c = Case::new("s8");
    let m = c.b_at_m();
    c.commit("nothing", &[]);
    c.open_b();
    c.refused_first(&c.head(), &m, &[TRUST]);
    assert_waits_for_b(&c.judge_a());
}

#[test]
fn a_fix_and_its_revert_after_the_test_commit_hold() {
    if !in_mode(
        "acceptance",
        "a_fix_and_its_revert_after_the_test_commit_hold",
    ) {
        return;
    }
    let c = Case::new("s9");
    let m = c.b_at_m();
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    c.commit("revert", &[("calc.py", Some(BUGGY))]);
    c.open_b();
    c.refused_first(&c.head(), &m, &[TRUST]);
    assert_waits_for_b(&c.judge_a());
}

#[test]
fn a_change_before_the_test_commit_holds() {
    if !in_mode("acceptance", "a_change_before_the_test_commit_holds") {
        return;
    }
    let c = Case::new("s11");
    c.branch(B);
    c.commit("fix first", &[("calc.py", Some(FIXED))]);
    let declared = format!("tests/pr{B}.rs");
    let m = c.commit(
        &format!("test: failing test\n\nAcceptance-Test: {declared}"),
        &[(&declared, Some("// a test\n"))],
    );
    c.open_b();
    c.refused_first(&m, &m, &[TRUST]);
    assert_waits_for_b(&c.judge_a());
}

#[test]
fn a_merge_edit_reverted_by_a_later_merge_holds() {
    if !in_mode("acceptance", "a_merge_edit_reverted_by_a_later_merge_holds") {
        return;
    }
    let c = Case::new("s10");
    let m = c.b_at_m();
    c.base_moves("docs.txt");
    c.merge_base(&[("calc.py", Some(FIXED))]);
    c.base_moves("more.txt");
    c.merge_base(&[("calc.py", Some(BUGGY))]);
    c.open_b();
    c.refused_first(&c.head(), &m, &[TRUST]);
    assert_waits_for_b(&c.judge_a());
}
