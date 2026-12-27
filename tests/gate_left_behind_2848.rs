//! Issue 2848: what an earlier passed review round left to fix stays named at the merge gate while
//! the review state does not hold it: the newest round is not established, no round read the head,
//! or the gate refused the head before it read the review. With the person's pass of a refusal of
//! the first two the head waits for the approval of the merge entry that names it; the third takes
//! no pass (Issue 2906).
//!
//! The world is that of `tests/gate_major_left_ways_2810.rs`, cut down (that file stays as it is).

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
const NOTES: &str = "docs/notes.md";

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

/// One project under `acceptance`: pull request 7 of task `p`, a task of a range approved under
/// `acceptance`; one commit that adds `file`, told ready with CI passed.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
    file: String,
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
            name: name.to_string(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
            file: file.to_string(),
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
        c.push("The change", "one\n");
        c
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

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn append(&self, kind: &str, payload: Value) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("p"),
                ..Default::default()
            })
            .unwrap()
    }

    /// The project is under `human`.
    fn human(&self) {
        self.append(
            "config_set",
            json!({"project": self.name, "key": "merge_approval_mode", "value": "human"}),
        );
    }

    /// GitHub names `head` as pull request 7's.
    fn view(&self, head: &str) {
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
    }

    /// A new head of pull request 7: a commit of `file`, its CI passed there, told ready.
    fn push(&mut self, msg: &str, content: &str) {
        self.head = self.commit(msg, &self.file.clone(), content);
        let head = &self.head;
        self.git(&["update-ref", "refs/pull/7/head", head]);
        self.view(head);
        let w = StateWriter::open(&self.db).unwrap();
        prwatch::register(&w, "pr_opened", "p", &self.repo, 7, head).unwrap();
        drop(w);
        let run = json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                         "completed_at": T1, "suite": 1});
        let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
        for (kind, line) in [("check-runs", run), ("runs", made)] {
            std::fs::write(self.gh.join(format!("{head}.{kind}")), format!("{line}\n")).unwrap();
        }
        self.append(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": "passed",
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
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

    /// A diff round of the head with its start, its end and its answer; the answer's number.
    fn round(&self, verdict: &str, mut answer: Value) -> i64 {
        let start = self.append(
            "codex_round_started",
            json!({"task": "p", "mode": "diff", "round": 1, "allowed": 3, "base": self.base,
                   "head": self.head, "ended_recorded": true}),
        );
        self.append(
            "codex_round_ended",
            json!({"task": "p", "mode": "diff", "round": 1, "head": self.head,
                   "started": start, "verdict": verdict, "counted": true}),
        );
        for (k, v) in [
            ("verdict", json!(verdict)),
            ("kind", json!("diff")),
            ("reader", json!("codex")),
            ("round", json!(1)),
            ("allowed", json!(3)),
            ("head", json!(self.head)),
            ("started", json!(start)),
        ] {
            answer[k] = v;
        }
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

    /// A passed round of the head that found `lines`; the gate's line of what it left.
    fn left(&self, lines: &[&str]) -> String {
        let count = |k: &str| lines.iter().filter(|l| l.starts_with(k)).count();
        let id = self.round(
            "passed",
            json!({"text": lines.join("\n"),
                   "findings": {"blocker": count("[Blocker]"), "major": count("[Major]"),
                                "minor": 0}}),
        );
        format!(
            "review of {}: passed by codex but it left {} finding(s) to fix (review {id}): {}",
            &self.head[..12],
            lines.len(),
            lines.join("; ")
        )
    }

    /// A round of the head whose reader gave no answer.
    fn not_established(&self) {
        self.round("not-established", json!({"reason": "the reader stopped"}));
    }

    fn person(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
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

    /// The newest stop of the gate, still the person's to answer: its number and its question.
    fn stop(&self) -> (i64, String) {
        self.conn()
            .query_row(
                "SELECT id, question FROM pending WHERE status = 'escalated'
                   AND json_extract(context_json, '$.stop_line') = 'gate'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// The person passes the newest stop of the gate.
    fn pass(&self) {
        let (id, _) = self.stop();
        let shown = self.context(&json!(id))["pass"]["case_sum"].clone();
        let v = self.person("pass", json!({"id": id, "shown": shown}));
        assert_eq!(v["status"], json!("passed"), "{v}");
    }

    fn attempts(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The head is refused, by a reason that names `line` and warns nobody yet. The person may
    /// pass it: the question names the line too, and says that an approval follows.
    fn refused(&self, state: Option<&str>, line: &str) {
        let args = json!({"repo": self.repo, "pr": 7, "head": self.head});
        let v = self.person("gate", args);
        assert_eq!(v["allow"], json!(false), "{v}");
        assert_ne!(v["warn"], json!(true), "{v}");
        let v = self.request();
        assert_eq!(v["status"], json!("refused"), "{v}");
        assert_eq!(v["review"]["state"].as_str(), state, "{v}");
        let (_, question) = self.stop();
        for text in [v["reason"].as_str().unwrap(), question.as_str()] {
            assert!(text.contains(line), "{text}");
            assert!(text.contains(FOLLOWS), "{text}");
        }
    }

    /// The head is refused before the gate read the review, by a reason and a question that name
    /// `line`.
    fn refused_unread(&self, line: &str) {
        let args = json!({"repo": self.repo, "pr": 7, "head": self.head});
        let v = self.person("gate", args);
        assert_eq!(v["allow"], json!(false), "{v}");
        assert_ne!(v["warn"], json!(true), "{v}");
        let v = self.request();
        assert_eq!(v["status"], json!("refused"), "{v}");
        assert!(v["review"]["state"].is_null(), "{v}");
        let (_, question) = self.stop();
        for text in [v["reason"].as_str().unwrap(), question.as_str()] {
            assert!(text.contains(line), "{text}");
        }
    }

    /// The request lands nothing: it waits for the person's approval of an entry that warns of
    /// `line`. That entry's number.
    fn waits(&self, line: &str) -> Value {
        let v = self.request();
        assert_eq!(v["status"], json!("pending"), "{v}");
        assert_eq!(self.attempts(), 0);
        let entry = self.context(&v["pending_id"]);
        let warnings = entry["warnings"].as_array().unwrap();
        assert!(warnings.contains(&json!(line)), "{entry}");
        // The entry is that approval: it speaks of no refusal still to pass.
        assert!(
            !entry["text"].as_str().unwrap().contains(FOLLOWS),
            "{entry}"
        );
        v["pending_id"].clone()
    }

    /// The person's one approval of the entry `id` lands the head.
    fn approve(&self, id: &Value) {
        let shown = self.context(id)["text_sum"].clone();
        let v = self.person(
            "merge",
            json!({"action": "approve", "id": id, "shown": shown}),
        );
        assert_eq!(v["status"], json!("accepted"), "{v}");
        assert_eq!(self.attempts(), 1);
    }
}

#[test]
fn a_major_stays_named_after_a_round_that_is_not_established() {
    let c = Case::new("glb-notest", TEST);
    let line = c.left(&[MAJOR]);
    c.not_established();
    c.refused(Some("not-established"), &line);
    c.pass();
    let id = c.waits(&line);
    c.approve(&id);
}

/// The state `blockers` held it until the round after.
#[test]
fn a_blocker_alone_stays_named_after_a_round_that_is_not_established() {
    let c = Case::new("glb-blocker", TEST);
    let line = c.left(&[BLOCKER]);
    c.not_established();
    c.refused(Some("not-established"), &line);
    c.pass();
    c.waits(&line);
}

#[test]
fn what_is_left_stays_named_at_a_head_no_round_read() {
    for (name, file) in [("glb-stale", TEST), ("glb-stale-docs", NOTES)] {
        let mut c = Case::new(name, file);
        let line = c.left(&[BLOCKER, MAJOR]);
        c.push("More", "two\n");
        c.not_established();
        c.refused(Some("stale"), &line);
        c.pass();
        let id = c.waits(&line);
        c.approve(&id);
    }
}

/// GitHub names another head: refused before the gate reads the review, so no state is given.
#[test]
fn what_is_left_stays_named_by_a_refusal_that_read_no_review() {
    let c = Case::new("glb-unread", TEST);
    let line = c.left(&[MAJOR]);
    c.not_established();
    c.view(C);
    c.refused_unread(&line);
    // GitHub names the head again: refused after the review is read, which the person may pass.
    c.view(&c.head);
    c.refused(Some("not-established"), &line);
    c.pass();
    c.waits(&line);

    // A Blocker alone, which no state holds here, also when its round is the newest.
    let c = Case::new("glb-unread-blocker", TEST);
    let line = c.left(&[BLOCKER]);
    c.view(C);
    c.refused_unread(&line);
}

#[test]
fn under_human_the_entry_names_what_the_state_does_not_hold() {
    let c = Case::new("glb-human", TEST);
    c.human();
    let line = c.left(&[BLOCKER, MAJOR]);
    c.not_established();
    let id = c.waits(&line);
    c.approve(&id);

    let mut c = Case::new("glb-human-stale", TEST);
    c.human();
    let line = c.left(&[MAJOR]);
    c.push("More", "two\n");
    c.not_established();
    c.refused(Some("stale"), &line);
    c.pass();
    c.waits(&line);
}

/// Outside a range nobody is asked to pass a refusal: it names what is left and no pass.
#[test]
fn a_refusal_no_pass_lets_by_names_what_is_left_and_no_pass() {
    let c = Case::new("glb-no-pass", TEST);
    c.conn()
        .execute("UPDATE runs SET range_id = NULL", [])
        .unwrap();
    let line = c.left(&[MAJOR]);
    c.not_established();
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains(&line), "{v}");
    assert!(!reason.contains(FOLLOWS), "{v}");
}

/// The newest passed round is the one that counts: with nothing left in it, nothing is named.
#[test]
fn a_later_clean_round_leaves_nothing_named() {
    let c = Case::new("glb-clean", TEST);
    c.left(&[MAJOR]);
    c.left(&[]);
    c.not_established();
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(!reason.contains("to fix"), "{v}");
    assert!(!reason.contains(FOLLOWS), "{v}");
    c.left(&[]);
    let v = c.request();
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.attempts(), 1);
}
