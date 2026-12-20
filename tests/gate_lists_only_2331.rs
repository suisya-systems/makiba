//! Issue 2331: under `merge_approval_mode` `acceptance`, a pull request with no test commit whose
//! own change is only makiba's lists (and Markdown or `docs/`) is an entry for the person's
//! `makiba merge approve`, with a warning naming each list it changes (the safety-list warning for
//! `trust-paths`), and lands only on that approval. One that also changes a workflow keeps today's
//! verdict: refused, for the person to merge in the GitHub web UI. Under `human` nothing changes.
//!
//! The world is that of `tests/phase_setting_1535.rs`, copied (that file keeps its own), with a
//! pull request that has no test commit.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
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

const TRUST: &str = ".github/trust-paths";
const CHECKS: &str = ".github/check-paths";
const SERIAL: &str = ".makiba/serial-folders";
const WORKFLOW: &str = ".github/workflows/ci.yml";

const SAFETY_LIST: &str = "the pull request changes the list of safety tests (.github/trust-paths)";

/// The warning of each other list, as the gate words it.
fn list_warning(file: &str) -> String {
    format!("the pull request changes makiba's own list {file}, which no CI runs")
}

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs`, `<sha>.status` or `<sha>.runs` (the statuses
/// as `tests/gate_without_ci.rs` reads them).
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
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    base: String,
    /// Whether the repository has CI: a pull request's head then has a passed run.
    ci: bool,
}

impl Case {
    fn new(name: &str) -> Case {
        Case::with_ci(name, true)
    }

    /// A case whose base has a workflow when `ci`, and no CI at all otherwise.
    fn with_ci(name: &str, ci: bool) -> Case {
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
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
            ci,
        };
        let mut files = vec![
            ("calc.py", "def add(a, b):\n    return a + b\n"),
            ("pyproject.toml", "[project]\nname = 'x'\n"),
            (TRUST, "# safety\ntests/test_listed.py\n"),
            ("tests/test_listed.py", "def test_it():\n    assert True\n"),
        ];
        if ci {
            files.push((WORKFLOW, "on: push\n"));
        }
        c.base = c.commit("base", &files);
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
        git_in(&c.origin, &["checkout", "-q", "-b", "feature"]);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, text).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn answer_gh(&self, sha: &str, kind: &str, line: &Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    /// One commit of `files` and no test commit: PR 7, whose head passed CI (where the repository
    /// has CI), tied to the code task `t1`; its head passed a diff review with no finding when
    /// `reviewed`, else no review ran.
    fn pull_request(&self, files: &[(&str, &str)], reviewed: bool) -> String {
        let head = self.commit("lists", files);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let w = StateWriter::open(&self.db).unwrap();
        if self.ci {
            self.answer_gh(
                &head,
                "check-runs",
                &json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                        "completed_at": T1, "suite": 1}),
            );
            self.answer_gh(
                &head,
                "runs",
                &json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
            );
            w.append_event(&NewEvent {
                kind: "ci_completed",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": self.repo, "pr": 7, "head_oid": head,
                                      "status": "passed", "fail_count": 0, "pending_count": 0,
                                      "total_checks": 1, "probe_attempts": 1})),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
        } else {
            // The PR watch found no check at the head (as tests/gate_without_ci.rs records it).
            w.append_event(&NewEvent {
                kind: "ci_watch_failed",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": self.repo, "pr": 7, "head_oid": head,
                    "reason": "no_checks: the head has no check runs and no statuses"})),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
        }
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
        if reviewed {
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
        }
        head
    }

    /// A command; the secretary's merge request alone comes as a tool call.
    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        let tool = key == self.secretary && verb == "merge";
        self.door.handle(Some(key), verb, args, None, tool)
    }

    /// The secretary's merge request of `head`, which the PR watch read as ready.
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
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The person's `merge approve` of the entry `v` names, as they were shown it.
    fn approve(&self, v: &Value) -> Value {
        let id = v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"));
        let sum: String = Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT json_extract(context_json, '$.text_sum') FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        self.call(
            &self.person,
            "merge",
            json!({"action": "approve", "id": id, "shown": sum}),
        )
        .unwrap_or_else(|e| panic!("merge approve: {e:?}"))
    }

    /// The warnings of the entry `v` names in `lang`, as `makiba status` and the screen word them
    /// from the entry's `warnings` and `warning_parts`.
    fn worded(&self, v: &Value, lang: &str) -> Vec<String> {
        let id = v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"));
        let text: String = Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let context: Value = serde_json::from_str(&text).unwrap();
        let english: Vec<&str> = context["warnings"]
            .as_array()
            .unwrap_or_else(|| panic!("{context}"))
            .iter()
            .map(|w| w.as_str().unwrap())
            .collect();
        warning_words::lines(lang, &english, &context["warning_parts"])
    }

    /// The number of `merge_attempted` events.
    fn attempts(&self) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The request waits for the person, with `lines` among its warnings, and nothing was attempted.
fn assert_persons_entry(c: &Case, v: &Value, lines: &[&str]) {
    assert_eq!(v["status"], json!("pending"), "{v}");
    let warnings = v["warnings"].to_string();
    for line in lines {
        assert!(warnings.contains(line), "{line:?} not warned: {v}");
    }
    assert_eq!(c.attempts(), 0, "{v}");
}

#[test]
fn a_change_of_the_trust_list_alone_lands_only_on_the_persons_approval() {
    let name = "a_change_of_the_trust_list_alone_lands_only_on_the_persons_approval";
    if !in_mode("acceptance", name) {
        return;
    }
    let c = Case::new("lotrust");
    let head = c.pull_request(
        &[(TRUST, "# safety\ntests/test_listed.py\ncalc.py\n")],
        true,
    );
    let v = c.request(&head);
    assert_persons_entry(&c, &v, &[SAFETY_LIST]);
    let v = c.approve(&v);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.attempts(), 1, "{v}");
}

#[test]
fn each_list_a_change_of_lists_alone_touches_is_named() {
    if !in_mode(
        "acceptance",
        "each_list_a_change_of_lists_alone_touches_is_named",
    ) {
        return;
    }
    let c = Case::new("loeach");
    let head = c.pull_request(
        &[
            (CHECKS, "tests/\n"),
            (SERIAL, "roles/\n"),
            ("docs/lists.md", "the lists\n"),
        ],
        true,
    );
    let v = c.request(&head);
    assert_persons_entry(&c, &v, &[&list_warning(CHECKS), &list_warning(SERIAL)]);
    // The person reads each in their language.
    let en = c.worded(&v, "en");
    let ja = c.worded(&v, "ja");
    for file in [CHECKS, SERIAL] {
        assert!(en.contains(&list_warning(file)), "{en:?}");
        // The row of roles/locale/warnings/ja.tsv, escaped for the language check.
        let words = format!(
            "\u{3053}\u{306e}\u{30d7}\u{30eb}\u{30ea}\u{30af}\u{30a8}\u{30b9}\u{30c8}\u{306f} \
             makiba \u{306e}\u{4e00}\u{89a7} {file} \u{3092}\u{5909}\u{3048}\u{3066}\u{3044}\
             \u{307e}\u{3059}\u{3002}CI \u{306f}\u{3053}\u{306e}\u{4e00}\u{89a7}\u{3092}\
             \u{78ba}\u{304b}\u{3081}\u{307e}\u{305b}\u{3093}"
        );
        assert!(ja.contains(&words), "{ja:?}");
    }
}

#[test]
fn a_change_of_lists_alone_in_a_repository_without_ci_names_each_list() {
    if !in_mode(
        "acceptance",
        "a_change_of_lists_alone_in_a_repository_without_ci_names_each_list",
    ) {
        return;
    }
    // No CI and no diff review: still the person's entry, naming the list.
    let c = Case::with_ci("lonoci", false);
    let head = c.pull_request(&[(CHECKS, "tests/\n")], false);
    let v = c.request(&head);
    assert_persons_entry(
        &c,
        &v,
        &[
            "this repository has no CI",
            "(no diff review was run)",
            &list_warning(CHECKS),
        ],
    );
}

#[test]
fn a_change_of_lists_alone_with_no_review_is_still_the_persons_entry() {
    if !in_mode(
        "acceptance",
        "a_change_of_lists_alone_with_no_review_is_still_the_persons_entry",
    ) {
        return;
    }
    let c = Case::new("lonoreview");
    let head = c.pull_request(&[(TRUST, "calc.py\n")], false);
    let v = c.request(&head);
    assert_persons_entry(&c, &v, &[SAFETY_LIST, "(no diff review was run)"]);
}

#[test]
fn a_list_and_a_workflow_are_refused_to_the_web_ui_as_today() {
    if !in_mode(
        "acceptance",
        "a_list_and_a_workflow_are_refused_to_the_web_ui_as_today",
    ) {
        return;
    }
    let c = Case::new("loworkflow");
    let head = c.pull_request(
        &[(TRUST, "calc.py\n"), (WORKFLOW, "on: pull_request\n")],
        true,
    );
    let v = c.request(&head);
    assert_eq!(
        (&v["status"], &v["verdict"]),
        (&json!("refused"), &json!("no_manifest")),
        "{v}"
    );
    assert!(
        v["reason"]
            .as_str()
            .is_some_and(|r| r.contains("the person merges it in the GitHub web UI")),
        "{v}"
    );
    assert_eq!(c.attempts(), 0, "{v}");
}

#[test]
fn under_human_a_change_of_lists_alone_is_asked_as_before() {
    if !in_mode(
        "human",
        "under_human_a_change_of_lists_alone_is_asked_as_before",
    ) {
        return;
    }
    let c = Case::new("lohuman");
    let head = c.pull_request(&[(CHECKS, "tests/\n")], true);
    let v = c.request(&head);
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert!(
        !v.to_string().contains("makiba's own list"),
        "no warning of the lists under human: {v}"
    );
    assert_eq!(c.attempts(), 0, "{v}");
}
