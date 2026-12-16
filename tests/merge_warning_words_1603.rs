//! Issue 1603: the warnings of a merge entry are shown in the person's language, from fixed
//! sentences. The gate keeps beside each English line the parts it was made of
//! (`warning_parts`); the screen model's `merges[].warning_lines` and `makiba merge approve` word
//! them. The English `warnings`, the printed text and its sum are as before. A part whose English
//! wording is not the stored line is not used: the line is shown as it was written.
//!
//! The gate's world is that of `tests/gate_without_ci.rs` and
//! `tests/gate_test_commit_edits_existing.rs` (helpers copied): the door on real git
//! repositories, `gh` a stand-in script. The Japanese is written as escapes:
//! tools/check_language.py allows none here.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Once, OnceLock};
use tempfile::TempDir;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const OTHER: &str = "def test_other():\n    assert True\n";
const OTHER_EDITED: &str = "def test_other():\n    assert 1 == 1\n";

// ---- the fixed sentences ------------------------------------------------------------------------

fn ja_review_none(head: &str) -> String {
    format!(
        "{head} \u{306e}\u{30ec}\u{30d3}\u{30e5}\u{30fc}: \u{306a}\u{3057}\u{ff08}\u{5dee}\u{5206}\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{306f}\u{5b9f}\u{884c}\u{3055}\u{308c}\u{3066}\u{3044}\u{307e}\u{305b}\u{3093}\u{ff09}"
    )
}

fn ja_review_blockers(head: &str, reader: &str, n: &str) -> String {
    format!(
        "{head} \u{306e}\u{30ec}\u{30d3}\u{30e5}\u{30fc}: {reader} \u{306f}\u{5408}\u{683c}\u{3068}\u{3057}\u{307e}\u{3057}\u{305f}\u{304c}\u{3001}\u{30d6}\u{30ed}\u{30c3}\u{30ab}\u{30fc}\u{304c} {n} \u{4ef6}\u{898b}\u{3064}\u{304b}\u{3063}\u{3066}\u{3044}\u{307e}\u{3059}"
    )
}

fn ja_review_not_established(head: &str, reason: &str) -> String {
    format!(
        "{head} \u{306e}\u{30ec}\u{30d3}\u{30e5}\u{30fc}: \u{7d50}\u{679c}\u{304c}\u{51fa}\u{3066}\u{3044}\u{307e}\u{305b}\u{3093}\u{ff08}{reason}\u{ff09}"
    )
}

fn ja_tests_edited(files: &str) -> String {
    format!(
        "\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3088}\u{308a}\u{524d}\u{304b}\u{3089}\u{3042}\u{308b}\u{30c6}\u{30b9}\u{30c8}\u{304c}\u{66f8}\u{304d}\u{63db}\u{3048}\u{3089}\u{308c}\u{3066}\u{3044}\u{307e}\u{3059}\u{ff08}\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{306e}\u{5f8c}\u{306b}\u{5ba3}\u{8a00}\u{306a}\u{3057}\u{3067}\u{3001}\u{307e}\u{305f}\u{306f}\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{81ea}\u{4f53}\u{3067}\u{ff09}: {files}"
    )
}

fn ja_helpers_changed(files: &str) -> String {
    format!(
        "\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{306e}\u{5f8c}\u{3067}\u{30c6}\u{30b9}\u{30c8}\u{306e}\u{88dc}\u{52a9}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{304c}\u{5909}\u{308f}\u{3063}\u{3066}\u{3044}\u{307e}\u{3059}\u{3002}\u{76f4}\u{3057}\u{305f}\u{306e}\u{304b}\u{5f31}\u{3081}\u{305f}\u{306e}\u{304b}\u{306f}\u{3001}\u{898f}\u{5247}\u{3067}\u{306f}\u{898b}\u{5206}\u{3051}\u{3089}\u{308c}\u{307e}\u{305b}\u{3093}: {files}"
    )
}

const JA_NO_CI: &str = "\u{3053}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}\u{306b}\u{306f} CI \u{304c}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{3053}\u{306e}\u{5909}\u{66f4}\u{3092}\u{52d5}\u{304b}\u{3057}\u{305f}\u{306e}\u{306f}\u{30ef}\u{30fc}\u{30ab}\u{30fc}\u{3060}\u{3051}\u{3067}\u{3059}";

fn ja_range_mode(id: &str, approved: &str, mode: &str) -> String {
    format!(
        "\u{627f}\u{8a8d}\u{6e08}\u{307f}\u{4f5c}\u{696d} #{id} \u{306f}\u{30de}\u{30fc}\u{30b8}\u{627f}\u{8a8d}\u{306e}\u{8a2d}\u{5b9a} {approved} \u{3067}\u{627f}\u{8a8d}\u{3055}\u{308c}\u{307e}\u{3057}\u{305f}\u{304c}\u{3001}\u{4eca}\u{306e}\u{8a2d}\u{5b9a}\u{306f} {mode} \u{3067}\u{3059}"
    )
}

const JA_WARNINGS: &str = "\u{8b66}\u{544a}";
const JA_TEST_COMMIT: &str = "\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}";
const JA_BASE: &str = "\u{30d9}\u{30fc}\u{30b9}";
const JA_HEAD: &str = "\u{6700}\u{65b0}\u{30b3}\u{30df}\u{30c3}\u{30c8}";
const JA_NONE: &str = "\u{306a}\u{3057}";

// ---- the gate's world ---------------------------------------------------------------------------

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

static HOME: OnceLock<TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder and the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's door reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "0");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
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
    _tmp: TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    base: String,
}

impl Case {
    fn new(name: &str, files: &[(&str, Option<&str>)]) -> Case {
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
        let run = w
            .upsert_run(&RunUpsert {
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
                "UPDATE projects SET origin_url = ?2, default_branch = 'main' WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [run],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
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
            base: String::new(),
        };
        c.base = c.commit("base", files);
        let clone = home.join("repos").join(name);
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
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content.unwrap()).unwrap();
        }
        // Without an index git reads every file (Issue 1521).
        let _ = std::fs::remove_file(self.origin.join(".git/index"));
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// Publish HEAD as PR 7's head, tied to `t1` by a watch.
    fn publish(&self) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head, "headRefName": "feature"});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        self.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES
                 (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                rusqlite::params![self.repo, head],
            )
            .unwrap();
        head
    }

    fn event(&self, kind: &str, payload: Value) {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
    }

    fn ci(&self, status: &str, head: &str) {
        self.event(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    fn answer(&self, sha: &str, kind: &str, line: Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    /// Every commit of the pull request but its head failed in CI, and the head passed.
    fn ci_all(&self) -> String {
        let head = self.publish();
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer(
                sha,
                "check-runs",
                json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                       "completed_at": T1, "suite": 1}),
            );
            self.answer(
                sha,
                "runs",
                json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
            );
            if !ok {
                self.ci("failed", sha);
            }
        }
        self.ci("passed", &head);
        head
    }

    /// A diff review the worker of `t1` ran, recorded as the door records it.
    fn review(&self, verdict: &str, head: &str, blocker: i64, reason: Option<&str>) {
        let answer = json!({"verdict": verdict, "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head, "reason": reason,
                            "findings": {"blocker": blocker, "major": 0, "minor": 0}});
        self.conn()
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

    /// `t1` is a task of a range approved under `acceptance`.
    fn in_range(&self) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [self.name.as_str()],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        w.conn()
            .execute("UPDATE runs SET range_id = ?1 WHERE task_id = 't1'", [id])
            .unwrap();
        id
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

    /// The secretary's `merge` request for PR 7 at `head`: its pending entry's warnings.
    fn request(&self, head: &str) -> Vec<String> {
        self.told_ready(7, head);
        let a = self
            .door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge request: {e:?}"));
        assert_eq!(a["status"], json!("pending"), "{a}");
        a["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap().to_string())
            .collect()
    }
}

// ---- reading an entry -----------------------------------------------------------------------------

/// The one entry of the screen model's `merges` in `lang`.
fn entry(db: &Path, lang: &str) -> Value {
    let status = makiba::status_local::read(db).unwrap();
    let m = screen::model(&status, NOW_MS, &Words::new(lang));
    assert_eq!(m["merges"].as_array().unwrap().len(), 1, "{}", m["merges"]);
    m["merges"][0].clone()
}

/// The entry in Japanese has `want` as its lines and the English `warnings` unchanged; in English
/// the lines are the warnings.
fn assert_lines(db: &Path, warnings: &[String], want: &[String]) {
    let ja = entry(db, "ja");
    assert_eq!(ja["warnings"], json!(warnings), "{ja}");
    assert_eq!(ja["warning_lines"], json!(want), "{ja}");
    let en = entry(db, "en");
    assert_eq!(en["warnings"], json!(warnings), "{en}");
    assert_eq!(en["warning_lines"], json!(warnings), "{en}");
}

// ---- 1. through the real gate -------------------------------------------------------------------

#[test]
fn a_pull_request_without_ci_or_review_is_warned_in_japanese() {
    let c = Case::new(
        "noci",
        &[("calc.py", Some(BUGGY)), ("README.md", Some("x\n"))],
    );
    c.commit("fix add", &[("calc.py", Some(FIXED))]);
    let head = c.publish();
    c.event(
        "ci_watch_failed",
        json!({"repo": c.repo, "pr": 7, "head_oid": head,
               "reason": "no_checks: the head has no check runs and no statuses"}),
    );
    let warnings = c.request(&head);
    let h = &head[..12];
    assert_eq!(
        warnings,
        [
            format!("review of {h}: none (no diff review was run)"),
            "this repository has no CI: nothing but the worker has run this change".to_string(),
        ]
    );
    assert_lines(&c.db, &warnings, &[ja_review_none(h), JA_NO_CI.to_string()]);
}

fn test_first(name: &str) -> Case {
    Case::new(
        name,
        &[
            ("calc.py", Some(BUGGY)),
            ("pyproject.toml", Some("[project]\nname = 'x'\n")),
            (".github/workflows/ci.yml", Some("on: push\n")),
            ("tests/test_other.py", Some(OTHER)),
        ],
    )
}

#[test]
fn edited_tests_blockers_and_the_range_mode_are_warned_in_japanese() {
    let c = test_first("edited");
    c.commit(
        "test: failing test\n\nAcceptance-Test: tests/test_calc.py",
        &[("tests/test_calc.py", Some(TEST))],
    );
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    c.commit(
        "touch another test",
        &[("tests/test_other.py", Some(OTHER_EDITED))],
    );
    let head = c.ci_all();
    c.review("passed", &head, 2, None);
    let range = c.in_range().to_string();
    let warnings = c.request(&head);
    let h = &head[..12];
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert_lines(
        &c.db,
        &warnings,
        &[
            ja_review_blockers(h, "codex", "2"),
            ja_tests_edited("tests/test_other.py"),
            ja_range_mode(&range, "acceptance", "human"),
        ],
    );
}

#[test]
fn a_changed_helper_and_a_review_with_no_result_are_warned_in_japanese() {
    let c = Case::new(
        "helper",
        &[
            ("calc.py", Some(BUGGY)),
            ("pyproject.toml", Some("[project]\nname = 'x'\n")),
            (".github/workflows/ci.yml", Some("on: push\n")),
            ("tests/common/helper.py", Some("X = 1\n")),
        ],
    );
    let m = c.commit(
        "test: failing test\n\nAcceptance-Test: tests/test_calc.py",
        &[("tests/test_calc.py", Some(TEST))],
    );
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    c.commit(
        "touch the helper",
        &[("tests/common/helper.py", Some("X = 2\n"))],
    );
    let head = c.ci_all();
    c.review("not-established", &head, 0, Some("the reader gave nothing"));
    let warnings = c.request(&head);
    let h = &head[..12];
    let before = c.git(&["rev-parse", &format!("{m}:tests/common/helper.py")]);
    let after = c.git(&["rev-parse", &format!("{head}:tests/common/helper.py")]);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert_lines(
        &c.db,
        &warnings,
        &[
            ja_review_not_established(h, "the reader gave nothing"),
            ja_helpers_changed(&format!(
                "tests/common/helper.py ({JA_TEST_COMMIT} {before}, {JA_HEAD} {after})"
            )),
        ],
    );
}

// ---- 2. entries written in the door's shape -----------------------------------------------------

/// A `state.db` with one open merge entry holding `warnings` and, when given, `parts`.
struct Org {
    dir: TempDir,
    text: String,
    id: i64,
}

impl Org {
    fn new(warnings: &[&str], parts: Option<Vec<Value>>) -> Org {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        let mut text = format!("Merge pull request o/r#7\nHead: {HEAD}\nGate: passed\n");
        for warning in warnings {
            text.push_str(&format!("Warning: {warning}\n"));
        }
        let mut context = json!({
            "repo": "o/r", "pr": 7, "head": HEAD, "method": "squash", "mode": "human",
            "gate_event": 0, "reason": "passed", "warnings": warnings,
            "requested_by": "secretary", "text_sum": "0".repeat(64), "text": text,
        });
        if let Some(p) = parts {
            context["warning_parts"] = json!(p);
        }
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json) VALUES
                 ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'Merge?', ?1)",
                [context.to_string()],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        Org { dir, text, id }
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("state.db")
    }
}

/// Each kind of warning as the gate words it, its parts and its Japanese sentence.
fn kinds() -> Vec<(String, Value, String)> {
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let ten: Vec<String> = (0..10).map(|i| format!("tools/c{i}.py")).collect();
    let ten_joined = ten.join(", ");
    vec![
        (
            "declared tests that head holds as git's clean merge of the test commit and the base: tests/a.rs (test commit none, base "
                .to_string()
                + &a
                + ", head "
                + &b
                + ")",
            json!({"key": "merged_tests", "changes": [{"path": "tests/a.rs",
                   "ids": [["test_commit", "none"], ["base", a], ["head", b]]}]}),
            format!(
                "\u{5ba3}\u{8a00}\u{3057}\u{305f}\u{30c6}\u{30b9}\u{30c8}\u{304c}\u{3001}\u{6700}\u{65b0}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3067}\u{306f}\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3068}\u{30d9}\u{30fc}\u{30b9}\u{3092} git \u{304c}\u{885d}\u{7a81}\u{306a}\u{304f}\u{7d71}\u{5408}\u{3057}\u{305f}\u{5185}\u{5bb9}\u{306b}\u{306a}\u{3063}\u{3066}\u{3044}\u{307e}\u{3059}: tests/a.rs ({JA_TEST_COMMIT} {JA_NONE}, {JA_BASE} {a}, {JA_HEAD} {b})"
            ),
        ),
        (
            "acceptance fails by construction: changed tests/a.rs; changed tests/b.rs".to_string(),
            json!({"key": "acceptance_ask", "records": "changed tests/a.rs; changed tests/b.rs"}),
            "\u{53d7}\u{3051}\u{5165}\u{308c}\u{30c1}\u{30a7}\u{30c3}\u{30af}\u{306f}\u{3001}\u{3053}\u{306e}\u{5909}\u{66f4}\u{306e}\u{6027}\u{8cea}\u{4e0a}\u{304b}\u{306a}\u{3089}\u{305a}\u{5931}\u{6557}\u{3057}\u{307e}\u{3059}: changed tests/a.rs; changed tests/b.rs"
                .to_string(),
        ),
        (
            "acceptance failed by construction, approved in pending 5: changed tests/a.rs"
                .to_string(),
            json!({"key": "acceptance_approved", "id": "5", "records": "changed tests/a.rs"}),
            "\u{53d7}\u{3051}\u{5165}\u{308c}\u{30c1}\u{30a7}\u{30c3}\u{30af}\u{304c}\u{5909}\u{66f4}\u{306e}\u{6027}\u{8cea}\u{4e0a}\u{5931}\u{6557}\u{3059}\u{308b}\u{3053}\u{3068}\u{306f}\u{3001}\u{78ba}\u{8a8d}\u{4e8b}\u{9805} 5 \u{3067}\u{627f}\u{8a8d}\u{6e08}\u{307f}\u{3067}\u{3059}: changed tests/a.rs"
                .to_string(),
        ),
        (
            "nothing checked this change before landing: only the worker has run it. Approving also says that this repository's automation only publishes (.github/workflows/p.yml abc)"
                .to_string(),
            json!({"key": "no_ci_publish", "files": ".github/workflows/p.yml abc"}),
            "\u{53d6}\u{308a}\u{8fbc}\u{3080}\u{524d}\u{306b}\u{3053}\u{306e}\u{5909}\u{66f4}\u{3092}\u{78ba}\u{304b}\u{3081}\u{305f}\u{3082}\u{306e}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{52d5}\u{304b}\u{3057}\u{305f}\u{306e}\u{306f}\u{30ef}\u{30fc}\u{30ab}\u{30fc}\u{3060}\u{3051}\u{3067}\u{3059}\u{3002}\u{627f}\u{8a8d}\u{3059}\u{308b}\u{3068}\u{3001}\u{3053}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}\u{306e}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{516c}\u{958b}\u{3059}\u{308b}\u{3060}\u{3051}\u{3060}\u{3068}\u{8a8d}\u{3081}\u{308b}\u{3053}\u{3068}\u{306b}\u{3082}\u{306a}\u{308a}\u{307e}\u{3059}\u{ff08}.github/workflows/p.yml abc\u{ff09}"
                .to_string(),
        ),
        (
            format!(
                "o/r#7 changes {ten_joined}, and 2 more, the project's check paths (it may add or tighten a check over its tests); open pull requests have test commits whose declared tests cannot change: #8 (task t8, test commit abcdef0: tests/x.rs); not read, so held as if waiting: #9 (task t9: boom); #8 may add a check too: the two hold each other, and the person decides their order"
            ),
            json!({"key": "order", "pr": "o/r#7", "paths": ten, "more": "2",
                   "waits": [{"n": "8", "task": "t8", "commit": "abcdef0", "files": "tests/x.rs"}],
                   "unread": [{"n": "9", "task": "t9", "why": "boom"}], "mutual": "#8"}),
            format!(
                "o/r#7 \u{306f}\u{30d7}\u{30ed}\u{30b8}\u{30a7}\u{30af}\u{30c8}\u{306e}\u{691c}\u{67fb}\u{30d1}\u{30b9} {ten_joined}, \u{307b}\u{304b} 2 \u{4ef6} \u{3092}\u{5909}\u{3048}\u{307e}\u{3059}\u{ff08}\u{30c6}\u{30b9}\u{30c8}\u{3078}\u{306e}\u{691c}\u{67fb}\u{3092}\u{5897}\u{3084}\u{3059}\u{304b}\u{53b3}\u{3057}\u{304f}\u{3059}\u{308b}\u{53ef}\u{80fd}\u{6027}\u{304c}\u{3042}\u{308a}\u{307e}\u{3059}\u{ff09}\u{3002}\u{672a}\u{30de}\u{30fc}\u{30b8}\u{306e}\u{30d7}\u{30eb}\u{30ea}\u{30af}\u{30a8}\u{30b9}\u{30c8}\u{306b}\u{3001}\u{5ba3}\u{8a00}\u{3057}\u{305f}\u{30c6}\u{30b9}\u{30c8}\u{3092}\u{3082}\u{3046}\u{5909}\u{3048}\u{3089}\u{308c}\u{306a}\u{3044}\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{304c}\u{3042}\u{308a}\u{307e}\u{3059}: #8\u{ff08}\u{30bf}\u{30b9}\u{30af} t8\u{3001}\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8} abcdef0: tests/x.rs\u{ff09}; \u{8aad}\u{3081}\u{306a}\u{304b}\u{3063}\u{305f}\u{306e}\u{3067}\u{3001}\u{5f85}\u{3063}\u{3066}\u{3044}\u{308b}\u{3082}\u{306e}\u{3068}\u{3057}\u{3066}\u{6271}\u{3044}\u{307e}\u{3059}: #9\u{ff08}\u{30bf}\u{30b9}\u{30af} t9: boom\u{ff09}; #8 \u{3082}\u{691c}\u{67fb}\u{3092}\u{5897}\u{3084}\u{3059}\u{304b}\u{3082}\u{3057}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}\u{4e92}\u{3044}\u{306b}\u{5f85}\u{3061}\u{5408}\u{3046}\u{306e}\u{3067}\u{3001}\u{9806}\u{756a}\u{306f}\u{3042}\u{306a}\u{305f}\u{304c}\u{6c7a}\u{3081}\u{307e}\u{3059}"
            ),
        ),
    ]
}

#[test]
fn the_other_kinds_are_worded_from_their_parts() {
    let kinds = kinds();
    let warnings: Vec<&str> = kinds.iter().map(|k| k.0.as_str()).collect();
    let parts: Vec<Value> = kinds.iter().map(|k| k.1.clone()).collect();
    let org = Org::new(&warnings, Some(parts));
    let owned: Vec<String> = warnings.iter().map(|w| w.to_string()).collect();
    let want: Vec<String> = kinds.iter().map(|k| k.2.clone()).collect();
    assert_lines(&org.db(), &owned, &want);
}

#[test]
fn a_line_its_parts_do_not_make_is_shown_as_written() {
    let no_ci = "this repository has no CI: nothing but the worker has run this change";
    let warnings = [
        // The parts make another file's line.
        "tests that were there before the test commit and are edited (after it and not declared, or in the test commit itself): tests/a.rs",
        "a warning of a kind nobody knows",
        no_ci,
        // No part at all for this one.
        no_ci,
    ];
    let parts = vec![
        json!({"key": "tests_edited", "files": "tests/other.rs"}),
        json!({"key": "unheard_of"}),
        json!({"key": "no_ci"}),
    ];
    let org = Org::new(&warnings, Some(parts));
    let e = entry(&org.db(), "ja");
    assert_eq!(
        e["warning_lines"],
        json!([warnings[0], warnings[1], JA_NO_CI, warnings[3]]),
        "{e}"
    );
    assert_eq!(e["warnings"], json!(warnings), "{e}");
}

#[test]
fn an_entry_written_without_parts_is_shown_as_before() {
    let warnings = ["this repository has no CI: nothing but the worker has run this change"];
    let org = Org::new(&warnings, None);
    let e = entry(&org.db(), "ja");
    assert!(e.get("warning_lines").is_none(), "{e}");
    assert_eq!(e["warnings"], json!(warnings), "{e}");
    let status = makiba::status_local::read(&org.db()).unwrap();
    let merge = &status["pending"][0]["merge"];
    assert!(merge.get("warning_parts").is_none(), "{merge}");
}

// ---- 3. the approve command ---------------------------------------------------------------------

/// What `makiba merge approve <id>` prints for `org` under the locale `locale`, answered no.
fn approve_answered_no(org: &Org, locale: &str) -> String {
    let home = org.dir.path().to_path_buf();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["merge", "approve", &org.id.to_string()])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("MAKIBA_STATE_DIR", &home)
        .env("LC_ALL", locale)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"n\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not approved"), "{stderr}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn merge_approve_lists_the_warnings_in_japanese_before_it_asks() {
    let no_ci = "this repository has no CI: nothing but the worker has run this change";
    let org = Org::new(&[no_ci], Some(vec![json!({"key": "no_ci"})]));
    let question = format!("Approve the merge of entry {}? [y/N] ", org.id);

    let en = approve_answered_no(&org, "C");
    assert!(en.starts_with(&org.text), "{en}");
    let between = en[org.text.len()..].strip_suffix(&question).unwrap();
    assert_eq!(between.lines().count(), 1, "{en}");
    assert!(between.starts_with("Merge approval mode: "), "{en}");

    let ja = approve_answered_no(&org, "ja_JP.UTF-8");
    assert!(ja.starts_with(&org.text), "{ja}");
    let between = ja[org.text.len()..].strip_suffix(&question).unwrap();
    let lines: Vec<&str> = between.lines().collect();
    assert_eq!(lines.len(), 3, "{ja}");
    assert!(lines[0].starts_with("Merge approval mode: "), "{ja}");
    assert_eq!(lines[1], JA_WARNINGS, "{ja}");
    assert_eq!(lines[2], format!("  {JA_NO_CI}"), "{ja}");
}

// ---- 4. the tables ------------------------------------------------------------------------------

#[test]
fn every_english_sentence_has_a_japanese_one() {
    let keys = |lang: &str| -> BTreeSet<String> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("roles/locale/warnings/{lang}.tsv"));
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .map(|l| l.split_once('\t').unwrap().0.to_string())
            .collect()
    };
    let en = keys("en");
    assert!(!en.is_empty());
    assert_eq!(en, keys("ja"));
}
