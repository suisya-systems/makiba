//! Issue 2810, beside `tests/gate_major_left_2810.rs`: the ways round the hold of a head whose
//! review left a Major. The person's pass of another refusal does not accept the findings, nor does
//! an approval of a change of makiba's lists whose warning told its Blockers only. The notice of
//! Issue 2078 also knows a head makibad asks for again once its CI has ended.
//!
//! The world is that of `tests/gate_major_left_2810.rs`, cut down (that file stays as its test
//! commit left it).

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::crosscheck::Crosscheck;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::Places;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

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
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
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

/// One project: pull request 7 of task `p`, one commit that changes `file`, told ready with CI
/// passed.
struct Case {
    tmp: tempfile::TempDir,
    name: String,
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
    fn new(name: &str, file: &str) -> Case {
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
        for task in ["p", "c1"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, 'p-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
                   FROM runs WHERE task_id = 'p'",
                [],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            tmp,
            name: name.to_string(),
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
        c.git(&["checkout", "-q", "-b", "feature", "main"]);
        c.head = c.commit("The change", file, "src/\n");
        c.publish();
        c
    }

    /// Task `c1`'s open pull request 11 with its test commit alone.
    fn other_task(&self) {
        self.git(&["checkout", "-q", "-b", "c1", "main"]);
        let msg = "test: c1\n\nAcceptance-Test: tests/test_c1.py";
        let test = "def test_c1():\n    assert False\n";
        let head = self.commit(msg, "tests/test_c1.py", test);
        self.git(&["update-ref", "refs/pull/11/head", &head]);
        prwatch::register(&self.writer(), "pr_opened", "c1", &self.repo, 11, &head).unwrap();
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, path: &str, content: &str) -> String {
        let dest = self.origin.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, content).unwrap();
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn append(&self, kind: &str, payload: Value) {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("p"),
                ..Default::default()
            })
            .unwrap();
    }

    fn ci(&self, status: &str) {
        self.append(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": self.head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// GitHub names `head` as pull request 7's.
    fn view(&self, head: &str) {
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
    }

    /// Pull request 7 at the head, its CI passed there, told ready.
    fn publish(&self) {
        let head = &self.head;
        self.git(&["update-ref", "refs/pull/7/head", head]);
        self.view(head);
        prwatch::register(&self.writer(), "pr_opened", "p", &self.repo, 7, head).unwrap();
        let run = json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                         "completed_at": T1, "suite": 1});
        let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
        for (kind, line) in [("check-runs", run), ("runs", made)] {
            std::fs::write(self.gh.join(format!("{head}.{kind}")), format!("{line}\n")).unwrap();
        }
        self.ci("passed");
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "p",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    /// A passed diff review of the head whose answer has these lines; its number.
    fn review(&self, lines: &[&str]) -> i64 {
        let count = |k: &str| lines.iter().filter(|l| l.starts_with(k)).count();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": self.head, "text": lines.join("\n"),
                            "findings": {"blocker": count("[Blocker]"),
                                         "major": count("[Major]"), "minor": 0}});
        let c = self.conn();
        c.execute(
            "INSERT INTO commands (actor, verb, status, result_json)
             VALUES (?1, 'review', 'done', ?2)",
            [
                makiba::spec::worker_agent_id("p"),
                json!({"result": answer}).to_string(),
            ],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    /// Make `p` a task of a range approved under `acceptance`.
    fn in_range(&self) {
        let c = self.conn();
        c.execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                     'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [&self.name],
        )
        .unwrap();
        c.execute(
            "UPDATE runs SET range_id = ?1 WHERE task_id = 'p'",
            [c.last_insert_rowid()],
        )
        .unwrap();
    }

    fn person(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
    }

    fn request(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn context(&self, id: &Value) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id.as_i64().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn approve(&self, id: &Value, shown: &Value) -> Result<Value, DoorError> {
        self.person(
            "merge",
            json!({"action": "approve", "id": id, "shown": shown}),
        )
    }

    /// The newest stop of line `gate` of `p`, still the person's to answer.
    fn stop(&self) -> Value {
        let id: i64 = self
            .conn()
            .query_row(
                "SELECT max(id) FROM pending WHERE status = 'escalated'
                   AND json_extract(context_json, '$.stop_line') = 'gate'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        json!(id)
    }

    fn pass(&self, id: &Value) {
        let shown = self.context(id)["pass"]["case_sum"].clone();
        let v = self
            .person("pass", json!({"id": id, "shown": shown}))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        assert_eq!(v["status"], json!("passed"), "{v}");
    }

    fn count(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The gate's line of what review `id` left.
    fn left(&self, id: i64, lines: &[&str]) -> String {
        format!(
            "review of {}: passed by codex but it left {} finding(s) to fix (review {id}): {}",
            &self.head[..12],
            lines.len(),
            lines.join("; ")
        )
    }
}

#[test]
fn a_pass_of_another_refusal_does_not_accept_the_findings_left() {
    let c = Case::new("mlw-pass", "calc.py");
    c.in_range();
    let first = ["[Major] calc.py:1 - wrong - mend"];
    let line = c.left(c.review(&first), &first);
    // The head has no test commit: refused, and the stop names what is left too.
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    assert!(v["reason"].as_str().unwrap().contains(&line), "{v}");
    let old = c.stop();
    c.pass(&old);
    // Another round at the same head left another finding: the pass was not of that.
    let second = ["[Major] calc.py:1 - also wrong - mend"];
    let line = c.left(c.review(&second), &second);
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let stop = c.stop();
    assert_ne!(stop, old);
    // Passed, the head waits for the approval of its merge entry, which lands it.
    c.pass(&stop);
    let v = c.request();
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert_eq!(c.count("merge_attempted"), 0);
    let entry = c.context(&v["pending_id"]);
    assert_eq!(entry["warnings"], json!([line]), "{entry}");
    let landed = c.approve(&v["pending_id"], &entry["text_sum"]).unwrap();
    assert_eq!(landed["status"], json!("accepted"), "{landed}");
    assert_eq!(c.count("merge_attempted"), 1);
}

/// GitHub names another head than the one CI passed at: refused before the gate reads the review.
fn refused_unread(name: &str, line: &str) -> (Case, String) {
    let c = Case::new(name, ".makiba/serial-folders");
    c.in_range();
    let line = c.left(c.review(&[line]), &[line]);
    c.view(C);
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    assert!(v["review"].is_null(), "{v}");
    let named = v["reason"].as_str().unwrap().contains(&line);
    assert_eq!(named, line.contains("[Major]"), "{v}");
    (c, line)
}

fn assert_waits_for_approval(c: &Case, line: &str) {
    let v = c.request();
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert_eq!(c.count("merge_attempted"), 0);
    let entry = c.context(&v["pending_id"]);
    let warnings = entry["warnings"].as_array().unwrap();
    assert!(warnings.contains(&json!(line)), "{entry}");
}

#[test]
fn a_pass_of_a_refusal_that_read_no_review_does_not_accept_the_findings_left() {
    let (c, line) = refused_unread("mlw-unread", "[Major] a - b - c");
    c.pass(&c.stop());
    assert_waits_for_approval(&c, &line);
    // With nothing left to fix the refusal is as before.
    refused_unread("mlw-unread-none", "[Minor] a - b - c");
}

#[test]
fn a_head_refused_before_the_review_was_read_goes_on_once_the_cause_is_gone() {
    let (c, line) = refused_unread("mlw-gone", "[Major] a - b - c");
    c.view(&c.head);
    assert_waits_for_approval(&c, &line);
}

/// Refused after the review is read: the change of the lists waits for the other pull request.
#[test]
fn a_pass_of_a_later_refusal_does_not_accept_the_findings_left() {
    let c = Case::new("mlw-later", ".makiba/serial-folders");
    c.other_task();
    c.in_range();
    let lines = ["[Major] a - b - c"];
    let line = c.left(c.review(&lines), &lines);
    let v = c.request();
    assert_eq!(v["verdict"], json!("merge_order"), "{v}");
    assert!(v["reason"].as_str().unwrap().contains(&line), "{v}");
    c.pass(&c.stop());
    assert_waits_for_approval(&c, &line);
}

/// The answer counts one Blocker and lists one Major: two findings.
#[test]
fn a_major_listed_but_not_counted_is_named_beside_a_blocker_counted_but_not_listed() {
    let c = Case::new("mlw-uneven", ".makiba/serial-folders");
    c.review(&["[Major] d - e - f"]);
    c.conn()
        .execute(
            "UPDATE commands SET result_json = json_set(result_json,
               '$.result.findings.blocker', 1, '$.result.findings.major', 0)
             WHERE verb = 'review'",
            [],
        )
        .unwrap();
    let v = c.request();
    assert_eq!(v["status"], json!("pending"), "{v}");
    let entry = c.context(&v["pending_id"]);
    let text = entry["warnings"].to_string();
    assert!(text.contains("it left 2 finding(s) to fix"), "{entry}");
    assert!(text.contains("[Major] d - e - f"), "{entry}");
}

#[test]
fn a_refusal_for_a_blocker_names_the_major_beside_it() {
    let c = Case::new("mlw-refused", "calc.py");
    let both = ["[Blocker] calc.py:1 - bad - mend", "[Major] calc.py:2 - x"];
    let line = c.left(c.review(&both), &both);
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains(&line), "{reason}");
    assert!(!reason.contains("WARNING review of"), "{reason}");
}

#[test]
fn an_approval_of_the_lists_alone_holds_for_the_findings_it_showed() {
    let c = Case::new("mlw-lists", ".makiba/serial-folders");
    let first = ["[Blocker] a - b - c", "[Major] d - e - f"];
    let line = c.left(c.review(&first), &first);
    let v = c.request();
    assert_eq!(v["status"], json!("pending"), "{v}");
    let id = &v["pending_id"];
    let shown = c.context(id);
    let has = |context: &Value, line: &str| {
        let warnings = context["warnings"].as_array().unwrap();
        warnings.contains(&json!(line))
    };
    assert!(has(&shown, &line), "{shown}");
    // As many findings, but others.
    let second = ["[Blocker] a - b - c", "[Major] g - h - i"];
    let line = c.left(c.review(&second), &second);
    let r = c.approve(id, &shown["text_sum"]);
    assert!(r.is_err(), "{r:?}");
    assert_eq!(c.count("merge_attempted"), 0);
    let now = c.context(id);
    assert!(has(&now, &line), "{now}");
    let landed = c.approve(id, &now["text_sum"]).unwrap();
    assert_eq!(landed["status"], json!("accepted"), "{landed}");
}

/// The head was asked for and refused for an unfinished run; its CI, failed since, runs again.
#[test]
fn the_notice_says_that_makibad_asks_again_once_the_ci_has_ended() {
    let c = Case::new("mlw-ci", "calc.py");
    c.other_task();
    let places = Places {
        workers: c.tmp.path().join("workers"),
        docs: c.tmp.path().join("docs"),
        repos: init().join("repos"),
        settings: c.tmp.path().join("state/settings"),
        state_db: c.db.clone(),
    };
    let mut check = Crosscheck::new(places).every(Duration::ZERO);
    let w = c.writer();
    check.pass(&w).unwrap();
    assert_eq!(c.count("crosscheck_ended"), 0);
    let args = json!({"action": "request", "repo": c.repo, "pr": 7, "head": c.head});
    c.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
             VALUES ('secretary', 'merge', ?1, 'done', '{\"result\": {\"status\": \"refused\"}}',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [args.to_string()],
        )
        .unwrap();
    c.append(
        "acceptance_gate",
        json!({"repo": c.repo, "pr": 7, "head": c.head, "verdict": "rejected",
               "result": "rejected", "allow": false, "waits_for_ci": true}),
    );
    c.ci("failed");
    let start = Instant::now();
    while c.count("crosscheck_ended") == 0 {
        assert!(
            start.elapsed() < WAIT,
            "waited too long for the check's end"
        );
        check.pass(&w).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    let told: String = c
        .conn()
        .query_row(
            "SELECT body FROM messages WHERE recipient = 'secretary' AND body LIKE '%Landing %'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        told.contains(
            "makibad asks for its merge again by itself (after a pause, or once its CI has \
             ended), unless you hold it"
        ),
        "{told}"
    );
}
