//! Issue 1859: one stop is one question to the person.
//!
//! - `pending add` for a task that has an unanswered entry of the same stop is refused with that
//!   entry's number: a stop `makibad` wrote, or the secretary's own escalated design or
//!   review-round question.
//! - An add of a different stop of the same task makes its own entry.
//! - A stop `makibad` writes after the secretary's entry for it (`stop_line`) replaces that entry.
//!
//! The world is that of tests/fix_budget_base_merge.rs: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder with its origin URL
//! mapped to the local origin, `gh` is a stand-in (`MAKIBA_GH`), and the task's run belongs to an
//! active range of `budget_fixes` 1 written directly in `state.db`. No network and no socket.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; f="$FAKE_GH_DIR/$name/view.$3"
  if [ -e "$f" ]; then cat "$f"; exit 0; fi
  echo "no pull request $3" >&2; exit 1
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write `file` under `dir` and commit it; the new commit's id.
fn commit(dir: &Path, file: &str, text: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", text]);
    git(dir, &["rev-parse", "HEAD"])
}

const PR: i64 = 5;
const FIX_QUESTION: &str = "Should t1 go on past its fix budget?";

/// The task `t1` of a range, with its pull request recorded as opened.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    origin: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let root = root();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        commit(&origin, "src.txt", "base");
        let url = format!("https://github.com/o/{name}");
        let repos = root.join("repos");
        git(&repos, &["clone", "-q", origin.to_str().unwrap(), name]);
        let clone = repos.join(name);
        git(&clone, &["remote", "set-url", "origin", &url]);
        let rewrite = format!("url.{}.insteadOf", origin.display());
        git(&clone, &["config", &rewrite, &url]);
        git(&origin, &["checkout", "-q", "-b", "feature"]);
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            branch: Some("feature"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, budget_fixes,
                                     brief_head, proposed_by, approved_by, approved_at, status)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1859]', 1, 5, 1,
                         'the brief head', 'secretary', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'), 'active')",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = last_insert_rowid() WHERE task_id = 't1'",
                [],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let case = Case {
            _tmp: tmp,
            name: name.into(),
            origin,
            db,
            door,
            secretary,
        };
        case.record("opened", "the work");
        case
    }

    fn handle(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, false)
    }

    /// Commit `text` on the pull request's branch and record its head with `state`.
    fn record(&self, state: &str, text: &str) {
        let head = commit(&self.origin, "work.txt", text);
        let name = &self.name;
        git(
            &self.origin,
            &["update-ref", &format!("refs/pull/{PR}/head"), &head],
        );
        let dir = root().join("answers").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let view = json!({"number": PR, "url": format!("https://github.com/o/{name}/pull/{PR}"),
                          "baseRefName": "main", "headRefOid": head, "headRefName": "feature"});
        std::fs::write(dir.join(format!("view.{PR}")), view.to_string()).unwrap();
        let r = self.handle(
            "pr",
            json!({"state": state, "repo": format!("o/{name}"), "pr": PR, "head": head,
                   "task": "t1"}),
        );
        assert!(r.is_ok(), "pr {state}: {r:?}");
    }

    /// The first fix, which reaches `budget_fixes` 1: `makibad` writes its stop.
    fn fix(&self) {
        self.record("pushed", "the first fix");
    }

    /// The secretary's `pending add` of `question`, with the keys of `more`.
    fn add(&self, question: &str, more: Value) -> Response {
        let mut args = json!({"action": "add", "task": "t1", "question": question,
                              "background": "b", "if_yes": "y", "if_no": "n", "recommend": "r",
                              "why": "w", "stop_kind": "other", "recommend_answer": "none"});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.handle("pending", args)
    }

    fn escalate(&self, id: i64) {
        self.handle("pending", json!({"action": "escalate", "id": id}))
            .unwrap_or_else(|e| panic!("escalate {id}: {e:?}"));
    }

    fn added(&self, question: &str, more: Value) -> i64 {
        let v = self
            .add(question, more.clone())
            .unwrap_or_else(|e| panic!("pending add {question:?} {more}: {e:?}"));
        v["id"].as_i64().unwrap()
    }

    /// The ids of the entries `pending list` shows as waiting.
    fn waiting(&self) -> Vec<i64> {
        let v = self.handle("pending", json!({"action": "list"})).unwrap();
        v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_i64().unwrap())
            .collect()
    }

    fn column(&self, sql: &str, id: i64) -> String {
        Connection::open(&self.db)
            .unwrap()
            .query_row(sql, [id], |r| r.get(0))
            .unwrap()
    }

    fn status_of(&self, id: i64) -> String {
        self.column("SELECT status FROM pending WHERE id = ?1", id)
    }
}

/// The add was refused as a conflict that names entry `id`.
fn refused_naming(r: Response, id: i64) {
    let e = r.expect_err("the add is refused");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(
        e.message.contains(&format!("pending entry {id} ")),
        "names the entry: {e:?}"
    );
}

#[test]
fn an_add_for_the_stop_makibad_holds_open_is_refused_with_its_number() {
    let c = Case::new("held");
    c.fix();
    let stops = c.waiting();
    assert_eq!(stops.len(), 1, "makibad's fix-budget stop: {stops:?}");
    let stop = stops[0];

    refused_naming(c.add(FIX_QUESTION, json!({})), stop);
    refused_naming(c.add(FIX_QUESTION, json!({"stop_line": "budget"})), stop);
    assert_eq!(
        c.waiting(),
        vec![stop],
        "the person's list shows one question"
    );
}

#[test]
fn an_add_for_a_different_stop_of_the_task_makes_its_own_entry() {
    let c = Case::new("different");
    c.fix();
    let stop = c.waiting()[0];

    let own = c.added("Which of the two names?", json!({"stop_line": "own"}));
    let tests = c.added("May it land?", json!({"stop_line": "tests"}));
    let design = c.added("Is the design right?", json!({"stop_kind": "design"}));
    let rounds = c.added(
        "Should t1 get 6 diff rounds in all?",
        json!({"review_rounds": 6}),
    );
    assert_eq!(c.waiting(), vec![stop, own, tests, design, rounds]);
}

#[test]
fn a_second_design_or_review_round_question_is_refused_with_the_first_ones_number() {
    let c = Case::new("twice");
    let design = c.added("Is the design right?", json!({"stop_kind": "design"}));
    let rounds = c.added(
        "Should t1 get 6 diff rounds in all?",
        json!({"review_rounds": 6}),
    );
    // Still open, neither has reached the person: the secretary may word another.
    let draft = c.added("May the design be built?", json!({"stop_kind": "design"}));
    c.handle("pending", json!({"action": "withdraw", "id": draft}))
        .unwrap();
    c.escalate(design);
    c.escalate(rounds);

    refused_naming(
        c.add("May the design be built?", json!({"stop_kind": "design"})),
        design,
    );
    refused_naming(
        c.add(
            "May t1 have 6 diff rounds in all?",
            json!({"review_rounds": 6}),
        ),
        rounds,
    );
    assert_eq!(c.waiting(), vec![design, rounds]);
}

#[test]
fn a_stop_makibad_writes_after_the_secretarys_entry_for_it_replaces_it() {
    let c = Case::new("after");
    let early = c.added(FIX_QUESTION, json!({"stop_line": "budget", "owner": true}));
    c.escalate(early);
    let other = c.added("Which of the two names?", json!({"stop_line": "own"}));

    c.fix();

    let waiting = c.waiting();
    assert_eq!(waiting.len(), 2, "one question for the stop: {waiting:?}");
    assert_eq!(waiting[0], other, "a question of its own stays");
    let stop = waiting[1];
    assert_eq!(c.status_of(early), "withdrawn");
    assert_eq!(
        c.column(
            "SELECT json_extract(context_json, '$.stop_line') FROM pending WHERE id = ?1",
            stop
        ),
        "budget"
    );
    // The owner's mark goes over to the entry that stays.
    assert_eq!(
        c.column(
            "SELECT CAST(coalesce(json_extract(context_json, '$.owner'), 0) AS TEXT)
             FROM pending WHERE id = ?1",
            stop
        ),
        "1"
    );
    // The secretary is told the new number in place of the one it holds.
    let told = c.column(
        "SELECT body FROM messages WHERE recipient = 'secretary'
         AND body LIKE '%pending entry ' || ?1 || ' %' ORDER BY id DESC LIMIT 1",
        early,
    );
    assert!(
        told.contains(&format!("pending entry {stop} ")),
        "names the entry that stays: {told}"
    );
}

#[test]
fn a_hand_merge_request_replaces_the_secretarys_entry_for_the_same_stop() {
    let c = Case::new("hand");
    let early = c.added("May t1 land as it is?", json!({"stop_line": "tests"}));
    c.handle(
        "merge",
        json!({"action": "hand", "repo": "o/hand", "pr": PR, "reason": "it edits a test"}),
    )
    .unwrap();
    assert_eq!(c.status_of(early), "withdrawn");
    let waiting = c.waiting();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    // A later add for that stop is refused with the request's number; a question of another
    // matter is asked, as the request itself takes no yes or no.
    refused_naming(
        c.add("May t1 land as it is?", json!({"stop_line": "tests"})),
        waiting[0],
    );
    c.added("Which of the two names?", json!({}));
}
