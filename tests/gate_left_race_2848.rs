//! Issue 2848, beside `tests/gate_left_behind_2848.rs` (whose world this is, cut down): what is
//! left to fix is read as the ledger stands when the gate answers, also when a review round ended
//! while the gate ran; and it stays named at a head for which no round has started.
//!
//! The round ends at a moment of the gate's own: while `hook` is in the case's folder, the
//! stand-in's `pr view` first runs this binary's helper mode, which records the round's answer.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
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

const MAJOR: &str = "[Major] a:1 - a finding - a fix";
const BLOCKER: &str = "[Blocker] a:1 - it is wrong - a fix";
/// What a refusal the person may pass says of the step after it.
const FOLLOWS: &str = "the head waits for their approval of its merge entry";
/// A change of tests alone, which needs no test commit: only its review can refuse it.
const TEST: &str = "tests/test_a.py";
const CHANGED: &str = "the PR's task or its reviews changed while the gate ran; ask again";

/// Names the hook file in the helper mode's environment.
const HELPER: &str = "GATE_LEFT_RACE_HELPER";

const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if [ -e "$dir/hook" ]; then
    mv -f "$dir/hook" "$dir/hooked"
    GATE_LEFT_RACE_HELPER="$dir/hooked" "$GATE_LEFT_RACE_SELF" helper_mode_records_an_answer --exact --test-threads=1 >> "$dir/helper.log" 2>&1
  fi
  cat "$dir/view.$3"; exit 0
fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var("GATE_LEFT_RACE_SELF", std::env::current_exe().unwrap());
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

fn append(db: &Path, kind: &str, payload: &Value) -> i64 {
    StateWriter::open(db)
        .unwrap()
        .append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(payload),
            run_task_id: Some("p"),
            ..Default::default()
        })
        .unwrap()
}

/// A diff round of `head` with its start and its end, passed when it has `lines`, the findings it
/// left, and not established without; the number of its answer.
fn record(db: &Path, base: &str, head: &str, lines: Option<&[&str]>) -> i64 {
    let verdict = lines.map_or("not-established", |_| "passed");
    let start = append(
        db,
        "codex_round_started",
        &json!({"task": "p", "mode": "diff", "round": 1, "allowed": 3, "base": base,
                "head": head, "ended_recorded": true}),
    );
    append(
        db,
        "codex_round_ended",
        &json!({"task": "p", "mode": "diff", "round": 1, "head": head, "started": start,
                "verdict": verdict, "counted": true}),
    );
    let mut answer = json!({"result": {
        "verdict": verdict, "kind": "diff", "reader": "codex", "round": 1, "allowed": 3,
        "head": head, "started": start}});
    if let Some(lines) = lines {
        let count = |k: &str| lines.iter().filter(|l| l.starts_with(k)).count();
        answer["result"]["text"] = json!(lines.join("\n"));
        answer["result"]["findings"] =
            json!({"blocker": count("[Blocker]"), "major": count("[Major]"), "minor": 0});
    } else {
        answer["result"]["reason"] = json!("the reader stopped");
    }
    let c = Connection::open(db).unwrap();
    c.execute(
        "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
        [makiba::spec::worker_agent_id("p"), answer.to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// The helper mode the stand-in runs: with `GATE_LEFT_RACE_HELPER` naming the hook file, it
/// records the round that file tells of. Without, it is no test of its own.
#[test]
fn helper_mode_records_an_answer() {
    let Some(file) = std::env::var_os(HELPER) else {
        return;
    };
    let hook: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let text = |k: &str| hook[k].as_str().unwrap().to_string();
    let lines: Option<Vec<&str>> = hook["lines"]
        .as_array()
        .map(|a| a.iter().map(|l| l.as_str().unwrap()).collect());
    record(
        Path::new(&text("db")),
        &text("base"),
        &text("head"),
        lines.as_deref(),
    );
}

/// One project under `acceptance`: pull request 7 of task `p`, a task of a range approved under
/// `acceptance`; one commit of tests alone, told ready with CI passed.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
    head: String,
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
        let db = tmp.path().join("state/state.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "p",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, 'p-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
                   FROM runs WHERE task_id = 'p';
                 INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 SELECT project_id, '[1]', 1, 5, 'h', 'secretary', 'active', 'acceptance',
                        'person', strftime('%Y-%m-%dT%H:%M:%fZ','now')
                   FROM runs WHERE task_id = 'p';
                 UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = 'p';",
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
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
            head: String::new(),
        };
        c.commit("calc", "calc.py", "A = 1\n");
        c.commit("check", ".github/acceptance-check", "acceptance\n");
        c.base = c.commit("ci", ".github/workflows/ci.yml", "on: push\n");
        let repos = home.join("repos");
        git_in(&repos, &["clone", "-q", c.origin.to_str().unwrap(), name]);
        let clone = repos.join(name);
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let instead = format!("url.{}.insteadOf", c.origin.display());
        git_in(&clone, &["config", &instead, &url]);
        git_in(&c.origin, &["checkout", "-q", "-b", "feature", "main"]);
        c.push("The change", "one\n");
        c
    }

    fn commit(&self, msg: &str, path: &str, content: &str) -> String {
        let dest = self.origin.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, content).unwrap();
        git_in(&self.origin, &["add", "--all"]);
        git_in(&self.origin, &["commit", "-q", "-m", msg]);
        git_in(&self.origin, &["rev-parse", "HEAD"])
    }

    /// A new head of pull request 7: a commit of the test file, its CI passed there, told ready.
    fn push(&mut self, msg: &str, content: &str) {
        self.head = self.commit(msg, TEST, content);
        let head = &self.head;
        git_in(&self.origin, &["update-ref", "refs/pull/7/head", head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let w = StateWriter::open(&self.db).unwrap();
        prwatch::register(&w, "pr_opened", "p", &self.repo, 7, head).unwrap();
        drop(w);
        let run = json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                         "completed_at": T1, "suite": 1});
        let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
        for (kind, line) in [("check-runs", run), ("runs", made)] {
            std::fs::write(self.gh.join(format!("{head}.{kind}")), format!("{line}\n")).unwrap();
        }
        append(
            &self.db,
            "ci_completed",
            &json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": "passed",
                    "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
        append(
            &self.db,
            "queue_readiness",
            &json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "p",
                    "base": "main", "base_tip": self.base, "ci_base": self.base,
                    "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                    "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// A passed round of the head that found `lines`; its answer's number.
    fn round(&self, lines: &[&str]) -> i64 {
        record(&self.db, &self.base, &self.head, Some(lines))
    }

    /// A round of the head ends while the gate runs next: passed with the findings `lines`, or
    /// not established without.
    fn ends_during(&self, lines: Option<&[&str]>) {
        let hook = json!({"db": self.db, "base": self.base, "head": self.head, "lines": lines});
        std::fs::write(self.gh.join("hook"), hook.to_string()).unwrap();
    }

    fn request(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The secretary's request, which the gate refuses: its reason.
    fn refused(&self) -> String {
        let v = self.request();
        assert_eq!(v["status"], json!("refused"), "{v}");
        let reason = v["reason"].as_str().unwrap().to_string();
        // The state of the older round is in neither the answer nor the record.
        let recorded: String = self
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let recorded: Value = serde_json::from_str(&recorded).unwrap();
        for of in [&v, &recorded] {
            assert_eq!(of["review"].is_null(), reason.contains(CHANGED), "{of}");
        }
        reason
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The newest stop of the gate, still the person's to answer: its number and its context.
    fn stop(&self) -> (i64, Value) {
        let (id, context): (i64, String) = self
            .conn()
            .query_row(
                "SELECT id, context_json FROM pending WHERE status = 'escalated'
                   AND json_extract(context_json, '$.stop_line') = 'gate'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        (id, serde_json::from_str(&context).unwrap())
    }
}

/// Whatever the round before left, a finding of the round that ends meanwhile is named, and the
/// round before no more. The next request is judged anew: there the finding waits for the merge
/// entry.
#[test]
fn a_finding_of_a_round_that_ends_while_the_gate_runs_is_named() {
    for (name, before) in [("glr-found", vec![]), ("glr-other", vec![BLOCKER])] {
        let c = Case::new(name);
        c.round(&before);
        c.ends_during(Some(&[MAJOR]));
        let reason = c.refused();
        assert!(reason.contains(CHANGED), "{reason}");
        let id = c.count("SELECT max(id) FROM commands WHERE verb = 'review'");
        let line = format!(
            "review of {}: passed by codex but it left 1 finding(s) to fix (review {id}): {MAJOR}",
            &c.head[..12]
        );
        assert!(reason.contains(&line), "{reason}");
        assert!(!reason.contains(FOLLOWS), "{reason}");
        assert!(!reason.contains("findings {"), "{reason}");
        let v = c.request();
        assert_eq!(v["status"], json!("pending"), "{v}");
        let context: String = c
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [v["pending_id"].as_i64().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        let context: Value = serde_json::from_str(&context).unwrap();
        let warnings = context["warnings"].as_array().unwrap();
        assert!(warnings.contains(&json!(line)), "{context}");
    }
}

#[test]
fn a_finding_a_round_clears_while_the_gate_runs_is_not_named() {
    for (name, before) in [("glr-major", MAJOR), ("glr-blocker", BLOCKER)] {
        let c = Case::new(name);
        c.round(&[before]);
        c.ends_during(Some(&[]));
        let reason = c.refused();
        assert!(reason.contains(CHANGED), "{reason}");
        for old in ["to fix", "findings {", FOLLOWS] {
            assert!(!reason.contains(old), "{reason}");
        }
    }
}

/// Such a refusal is only to be asked again: its question offers no pass, which no later judgment
/// would match, and `makiba pass` of it is refused. The next request, with no round between, is
/// refused for what the newest round found, by a question of its own that can be passed.
#[test]
fn a_refusal_to_be_asked_again_offers_no_pass() {
    for (name, during) in [
        ("glr-pass-blocker", Some(&[BLOCKER][..])),
        ("glr-pass-none", None),
    ] {
        let c = Case::new(name);
        c.round(&[]);
        c.ends_during(during);
        let reason = c.refused();
        assert!(reason.contains(CHANGED), "{reason}");
        let (first, context) = c.stop();
        assert!(context["pass"].is_null(), "{context}");
        let args = json!({"id": first, "shown": "0"});
        let v = c
            .door
            .handle(Some(&c.person), "pass", args, None, false)
            .map(|v| v.to_string());
        assert!(v.is_err(), "{v:?}");

        let reason = c.refused();
        assert!(!reason.contains(CHANGED), "{reason}");
        let found = during.map_or("not established", |_| "1 blocker(s) found");
        assert!(reason.contains(found), "{reason}");
        let (second, context) = c.stop();
        assert_ne!(first, second);
        assert!(context["pass"].is_object(), "{context}");
        assert_eq!(
            c.count("SELECT count(*) FROM events WHERE kind = 'merge_attempted'"),
            0
        );
    }
}

/// No round has started at the new head: makibad asks the worker for one, not the person, and the
/// refusal names what the last round left.
#[test]
fn what_is_left_is_named_at_a_head_for_which_no_round_has_started() {
    let mut c = Case::new("glr-stale");
    let id = c.round(&[MAJOR]);
    let read = c.head.clone();
    c.push("More", "two\n");
    let reason = c.refused();
    let line = format!(
        "review of {}: passed by codex but it left 1 finding(s) to fix (review {id}): {MAJOR}",
        &read[..12]
    );
    assert!(reason.contains(&line), "{reason}");
    assert!(!reason.contains(FOLLOWS), "{reason}");
    for none in [
        "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
        "SELECT count(*) FROM pending",
    ] {
        assert_eq!(c.count(none), 0, "{none}");
    }
}
