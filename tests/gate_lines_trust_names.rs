//! Issue 2053: every test file a line or step of `src/lines.rs` names, as the base holds that
//! file, is on the list of safety tests, so no list has to be kept in step with it. A pull request
//! that drops such a name is warned and is the person's to decide, in either phase.
//!
//! The merge helpers are those of `tests/phase_setting_1535.rs`, copied and cut down (that file
//! keeps its own).

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::design_approval::trust_list;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::lines::{self, Holder};
use makiba::spec::{DoorError, Role};
use makiba::warning_words;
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
const ONE: &str = "def test_it():\n    assert True\n";
const TWO: &str = "def test_it():\n    assert 1 == 1\n";

const LIST: &str = ".github/trust-paths";
const LINES: &str = "src/lines.rs";
/// An existing test only `src/lines.rs` names.
const NAMED: &str = "tests/test_named.py";
/// An existing test nothing names.
const FREE: &str = "tests/test_free.py";
const NAMES_ONE: &str = "const HELD: &[&str] = &[\"tests/test_named.py\"];\n";
const NAMES_TWO: &str =
    "const HELD: &[&str] = &[\"tests/test_named.py\", \"tests/test_free.py\"];\n";
const NAMES_NONE: &str = "const HELD: &[&str] = &[];\n";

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

/// Run the calling test's body in a child of this binary under `merge_approval_mode`
/// `acceptance`: `true` in the child (run the body), `false` in the parent once the child passed.
fn under_acceptance(test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        assert_eq!(
            std::env::var(gate::MODE_ENV).as_deref(),
            Ok("acceptance"),
            "the child runs in its mode"
        );
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, "acceptance")
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{test} failed:\n{text}");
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

/// Write `files` (`None` removes one) in the repository `dir` and commit; the commit's id.
fn commit(dir: &Path, msg: &str, files: &[(&str, Option<&str>)]) -> String {
    for (path, content) in files {
        let dest = dir.join(path);
        match content {
            None => std::fs::remove_file(&dest).unwrap(),
            Some(text) => {
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, text).unwrap();
            }
        }
    }
    git_in(dir, &["add", "--all"]);
    git_in(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git_in(dir, &["rev-parse", "HEAD"])
}

/// A repository whose one commit holds `files`.
fn repository(files: &[(&str, Option<&str>)]) -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    git_in(tmp.path(), &["init", "-q", "-b", "main"]);
    let base = commit(tmp.path(), "base", files);
    (tmp, base)
}

#[test]
fn every_test_a_line_or_step_names_is_on_the_list_of_the_base() {
    let registry = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(LINES))
        .expect("the registry's source");
    let (tmp, base) = repository(&[(LIST, Some("# none\n")), (LINES, Some(&registry))]);
    let list = trust_list(tmp.path(), &base).expect("a readable list");
    let mut missing = Vec::new();
    for entry in lines::ENTRIES {
        for holder in entry.holders {
            if let Holder::Test { file, .. } = holder
                && !list
                    .iter()
                    .any(|l| l == file || (l.ends_with('/') && file.starts_with(l.as_str())))
            {
                missing.push(format!("{}: {file}", entry.id));
            }
        }
    }
    assert!(missing.is_empty(), "not on the list: {missing:?}");
}

#[test]
fn a_test_only_the_registry_of_the_base_names_is_never_everyday() {
    let (tmp, base) = repository(&[
        (LIST, Some("# none\n")),
        (LINES, Some(NAMES_ONE)),
        (NAMED, Some(ONE)),
        (FREE, Some(ONE)),
    ]);
    let repo = tmp.path();
    let head = commit(repo, "edit", &[(NAMED, Some(TWO)), (FREE, Some(TWO))]);
    assert!(gate::everyday_only(repo, &base, &head, &[FREE]));
    assert!(!gate::everyday_only(repo, &base, &head, &[NAMED]));
    assert!(!gate::everyday_only(repo, &base, &head, &[FREE, NAMED]));
    // The base's file decides: a head that names it no more changes nothing for this judgment.
    let head = commit(repo, "drop", &[(LINES, Some(NAMES_NONE))]);
    assert!(!gate::everyday_only(repo, &base, &head, &[NAMED]));
}

#[test]
fn the_registry_only_adds_to_a_list_that_can_be_read() {
    let (tmp, base) = repository(&[(LIST, Some("a/\n"))]);
    assert_eq!(trust_list(tmp.path(), &base), Some(vec!["a/".to_string()]));
    // No list at the base: still none, whatever the registry names.
    let (tmp, base) = repository(&[(LINES, Some(NAMES_ONE))]);
    assert_eq!(trust_list(tmp.path(), &base), None);
    // A registry that is held but is no regular file cannot be read: no list, the person is asked.
    let (tmp, _) = repository(&[(LIST, Some("a/\n"))]);
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::os::unix::fs::symlink("elsewhere.rs", tmp.path().join(LINES)).unwrap();
    let linked = commit(tmp.path(), "link", &[]);
    assert_eq!(trust_list(tmp.path(), &linked), None);
}

/// One pull request's world: an origin, the project's clone, `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    base: String,
}

impl Case {
    /// The base of a case: the bug, a list that names no test, a registry that names `NAMED`.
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
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let base = commit(
            &origin,
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (LIST, Some("# none\n")),
                (LINES, Some(NAMES_ONE)),
                (NAMED, Some(ONE)),
                (FREE, Some(ONE)),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", origin.display()),
                &url,
            ],
        );
        git_in(&origin, &["checkout", "-q", "-b", "feature"]);
        Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base,
        }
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

    /// The test commit, the fix and a commit of `files`; PR 7 whose earlier commits failed CI and
    /// whose head passed, tied to the code task `t1`, its head reviewed with no major.
    fn pull_request(&self, files: &[(&str, Option<&str>)]) -> String {
        commit(
            &self.origin,
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        commit(&self.origin, "fix", &[("calc.py", Some(FIXED))]);
        let head = commit(&self.origin, "more", files);
        git_in(&self.origin, &["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let range = format!("{}..{head}", self.base);
        for sha in git_in(&self.origin, &["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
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
                [self.repo.as_str(), head.as_str()],
            )
            .unwrap();
        let review = json!({"result": {"verdict": "passed", "kind": "diff", "reader": "codex",
            "round": 1, "allowed": 3, "head": head,
            "findings": {"blocker": 0, "major": 0, "minor": 0}}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [makiba::spec::worker_agent_id("t1"), review.to_string()],
            )
            .unwrap();
        head
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        let tool = key == self.secretary && verb == "merge";
        self.door.handle(Some(key), verb, args, None, tool)
    }

    fn set_phase(&self, phase: &str) {
        let project = self.repo.strip_prefix("o/").unwrap();
        self.call(
            &self.person,
            "config",
            json!({"action": "set", "key": "phase", "project": project, "value": phase}),
        )
        .unwrap_or_else(|e| panic!("config set phase: {e:?}"));
    }

    /// The secretary's merge request of `head`, after the PR watch's `ready` of it.
    fn request(&self, head: &str) -> Value {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 7, "head_oid": head,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
        drop(w);
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The `warnings` and `warning_parts` of the pending entry `id`.
    fn warned(&self, id: i64) -> (Vec<String>, Value) {
        let text: String = Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let context: Value = serde_json::from_str(&text).unwrap();
        let warnings = serde_json::from_value(context["warnings"].clone()).unwrap();
        (warnings, context["warning_parts"].clone())
    }
}

const DROPPED: &str = "the pull request drops tests from the list of safety tests (src/lines.rs)";

#[test]
fn a_dropped_name_is_the_persons_to_decide_in_either_phase() {
    if !under_acceptance("a_dropped_name_is_the_persons_to_decide_in_either_phase") {
        return;
    }
    for (name, phase, registry) in [
        ("lndropstable", "stable", Some(NAMES_NONE)),
        ("lndropearly", "early", Some(NAMES_NONE)),
        ("lnremoved", "stable", None),
    ] {
        let c = Case::new(name);
        c.set_phase(phase);
        let head = c.pull_request(&[(LINES, registry)]);
        let v = c.request(&head);
        assert_eq!(v["status"], json!("pending"), "{name}: {v}");
        let (warnings, parts) = c.warned(v["pending_id"].as_i64().unwrap());
        assert_eq!(warnings, [DROPPED], "{name}: {v}");
        let english: Vec<&str> = warnings.iter().map(String::as_str).collect();
        assert_eq!(
            warning_words::lines("en", &english, &parts),
            [DROPPED],
            "{name}"
        );
        let japanese = warning_words::lines("ja", &english, &parts);
        assert_ne!(japanese, [DROPPED], "{name}: no Japanese words");
        assert!(japanese[0].contains(LINES), "{name}: {japanese:?}");
    }
}

#[test]
fn an_added_name_is_not_warned() {
    if !under_acceptance("an_added_name_is_not_warned") {
        return;
    }
    let c = Case::new("lnadded");
    let head = c.pull_request(&[(LINES, Some(NAMES_TWO))]);
    let v = c.request(&head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
}
