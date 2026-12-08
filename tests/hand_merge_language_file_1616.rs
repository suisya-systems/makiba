//! Issue 1616: a pull request that changes the language check with a file that is not a regular
//! one can be landed only in the GitHub web UI, since no answer approves it. The merge gate puts
//! it to the person as a hand-merge request, as the other web-only landings: outside a range and
//! in one, and under a merge order of the person's outside a range. A change that the person's
//! yes can approve asks for no merge by hand.
//!
//! The world is that of `tests/language_check_gate.rs` (its helpers copied here).

// Some copied helpers are not used by every case.
#![allow(dead_code)]

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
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
const ALLOW: &str = "tools/language-allowlist.txt";
const CHECKER: &str = "tools/check_language.py";
const ALLOW_BASE: &str = "docs/old.md\n";
const ALLOW_305: &str = "docs/old.md\ndocs/design/screen-draft.ja.html\n";
const ALLOW_MORE: &str = "docs/old.md\ndocs/design/screen-draft.ja.html\ndocs/more.md\n";
const CHECKER_BASE: &str = "DIRS = ['src', 'docs']\n";
const CHECKER_NARROW: &str = "DIRS = ['src']\n";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`.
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
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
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
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            name: name.to_string(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            person,
            secretary,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (ALLOW, Some(ALLOW_BASE)),
                (CHECKER, Some(CHECKER_BASE)),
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

    /// The test commit (declaring `tests/test_calc.py`) and the fix, with `extra` in the fix.
    fn test_and_fix(&self, extra: &[(&str, Option<&str>)]) -> String {
        self.commit(
            "test: failing test\n\nAcceptance-Test: tests/test_calc.py",
            &[("tests/test_calc.py", Some(TEST))],
        );
        let mut files: Vec<(&str, Option<&str>)> = vec![("calc.py", Some(FIXED))];
        files.extend_from_slice(extra);
        self.commit("fix", &files)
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

    fn answer_gh(&self, sha: &str, kind: &str, lines: &[Value]) {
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
            self.answer_gh(
                sha,
                "check-runs",
                &[json!({"app": ACTIONS, "name": "test",
                         "conclusion": if ok { "success" } else { "failure" },
                         "completed_at": T1, "suite": 1})],
            );
            self.answer_gh(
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

    /// A run of task `task` in `review`, with no pull request.
    fn bare_run(&self, task: &str) {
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
    }

    /// The run of task `task` in `review`, its pull request `pr` recorded at `head`.
    fn run(&self, task: &str, pr: i64, head: &str) {
        self.bare_run(task);
        self.registered(task, pr, head);
    }

    /// A `pr_opened` of `task`'s run at `head`.
    fn registered(&self, task: &str, pr: i64, head: &str) {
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
                "INSERT OR IGNORE INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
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

    /// PR `pr` of task `t<pr>` from the base: its test commit and its fix (with `extra`), CI
    /// failed at the test commit and passed at the head, the head recorded and reviewed. Its head.
    fn pr(&self, pr: i64, extra: &[(&str, Option<&str>)]) -> String {
        self.branch(pr);
        self.test_and_fix(extra);
        self.landable(pr)
    }

    /// The current HEAD as PR `pr`'s head, with CI, the record and a passed review there.
    fn landable(&self, pr: i64) -> String {
        let task = format!("t{pr}");
        let head = self.ci_all(pr);
        self.run(&task, pr, &head);
        self.reviewed(&task, pr, &head);
        head
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(key), verb, args, None, false)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn gate_at(&self, pr: i64, head: &str) -> Value {
        self.ask(
            &self.person,
            "gate",
            json!({"repo": self.repo, "pr": pr, "head": head}),
        )
    }

    /// `<mode> <oid>` of `path` at `head`, as `git ls-tree` reads it.
    fn entry(&self, head: &str, path: &str) -> String {
        let line = self.git(&["ls-tree", head, "--", path]);
        let mut words = line.split_whitespace();
        let mode = words
            .next()
            .unwrap_or_else(|| panic!("{path} not at {head}"));
        let _kind = words.next().unwrap();
        let oid = words.next().unwrap();
        assert_eq!(oid.len(), 40, "{line}");
        format!("{mode} {oid}")
    }

    /// Make `task` a task of a range of this project approved under `mode`; the range's id.
    fn in_range(&self, task: &str, mode: &str) -> i64 {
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
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE task_id = ?2",
                rusqlite::params![id, task],
            )
            .unwrap();
        id
    }

    /// Every pending entry: (id, kind, status, question, context).
    fn entries(&self) -> Vec<(i64, String, String, String, Value)> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT id, kind, status, question, context_json FROM pending ORDER BY id")
            .unwrap();
        st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// PR `pr` of task `t<pr>`, whose fix makes the language check's allowlist a symbolic link.
    fn linked(&self, pr: i64) -> String {
        self.branch(pr);
        self.commit(
            "test: failing test\n\nAcceptance-Test: tests/test_calc.py",
            &[("tests/test_calc.py", Some(TEST))],
        );
        let dest = self.origin.join(ALLOW);
        std::fs::remove_file(&dest).unwrap();
        std::os::unix::fs::symlink("../docs/elsewhere.txt", &dest).unwrap();
        self.commit("fix", &[("calc.py", Some(FIXED))]);
        let head = self.landable(pr);
        assert!(self.entry(&head, ALLOW).starts_with("120000 "));
        head
    }

    /// The one pending entry, which asks the person to merge PR `pr` at `head` by hand, as the
    /// gate's answer `v` names it and the screen lists it under what needs the person.
    fn hand_request(&self, v: &Value, pr: i64, head: &str) -> (i64, Value) {
        assert_eq!(v["allow"], json!(false), "{v}");
        let all = self.entries();
        assert_eq!(all.len(), 1, "{all:?}");
        let (id, kind, status, question, context) = all.into_iter().next().unwrap();
        assert_eq!((kind.as_str(), status.as_str()), ("merge", "escalated"));
        assert_eq!(context["hand"], json!(true), "{context}");
        assert_eq!(context["cause"], json!("protected_path"), "{context}");
        assert_eq!(context["pr"], json!(pr), "{context}");
        assert_eq!(context["head"], json!(head), "{context}");
        assert_eq!(v["pending_id"], json!(id), "{v}");
        let words = Words::new("en").get("hand.protected_path");
        assert!(question.contains(&words), "{question}");
        assert!(question.contains("yourself on GitHub"), "{question}");

        let status = makiba::status_local::read(&self.db).unwrap();
        let model = screen::model(&status, 0, &Words::new("en"));
        let rows = model["hand_merges"].as_array().cloned().unwrap_or_default();
        assert_eq!(rows.len(), 1, "{model}");
        assert_eq!(rows[0]["id"], json!(id), "{model}");
        assert_eq!(rows[0]["reason"], json!(words), "{model}");
        (id, context)
    }
}

#[test]
fn outside_a_range_it_is_a_hand_merge_request() {
    if !in_mode("acceptance", "outside_a_range_it_is_a_hand_merge_request") {
        return;
    }
    let c = Case::new("h1");
    let head = c.linked(401);
    let v = c.gate_at(401, &head);
    assert_eq!(v["verdict"], json!("language_check"), "{v}");
    c.hand_request(&v, 401, &head);
}

#[test]
fn under_human_mode_too() {
    if !in_mode("human", "under_human_mode_too") {
        return;
    }
    let c = Case::new("h2");
    let head = c.linked(402);
    let v = c.gate_at(402, &head);
    c.hand_request(&v, 402, &head);
}

#[test]
fn a_range_task_gets_the_request_in_the_place_of_the_question() {
    if !in_mode(
        "acceptance",
        "a_range_task_gets_the_request_in_the_place_of_the_question",
    ) {
        return;
    }
    let c = Case::new("h3");
    let head = c.linked(403);
    let range = c.in_range("t403", "acceptance");
    let v = c.gate_at(403, &head);
    let (_, context) = c.hand_request(&v, 403, &head);
    assert_eq!(context["range_id"], json!(range), "{context}");
}

#[test]
fn a_merge_order_of_the_persons_is_named_by_the_request() {
    if !in_mode(
        "acceptance",
        "a_merge_order_of_the_persons_is_named_by_the_request",
    ) {
        return;
    }
    let c = Case::new("h4");
    let head = c.linked(404);
    c.ask(
        &c.secretary,
        "merge",
        json!({"action": "order", "repo": c.repo, "pr": 404, "after_pr": 9,
               "reason": "The person said so."}),
    );
    let v = c.gate_at(404, &head);
    assert_eq!(v["verdict"], json!("merge_order"), "{v}");
    c.hand_request(&v, 404, &head);
    let status = makiba::status_local::read(&c.db).unwrap();
    let after = &status["pending"][0]["merge"]["after"];
    assert_eq!(after[0]["number"], json!(9), "{status}");
}

#[test]
fn a_change_a_yes_can_approve_asks_for_no_merge_by_hand() {
    if !in_mode(
        "acceptance",
        "a_change_a_yes_can_approve_asks_for_no_merge_by_hand",
    ) {
        return;
    }
    let c = Case::new("h5");
    let head = c.pr(405, &[(ALLOW, Some(ALLOW_305))]);
    let v = c.gate_at(405, &head);
    assert_eq!(v["verdict"], json!("language_check"), "{v}");
    assert!(c.entries().is_empty(), "{:?}", c.entries());
}
