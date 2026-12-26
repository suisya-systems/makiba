//! Issue 2884, beside `issue_authors_read.rs`: what the first account found is worth.
//!
//! - The account a range read finds makibad signed in with is recorded at once, before anything
//!   else is read: one another request finds while that read is still under way does not count.
//! - A comment GitHub first says was edited, and then knows no edit of, or none as late, is left
//!   out.
//! - An approval on a read older than the setting is refused as stale to the person; another
//!   agent is refused the approval itself.
//!
//! The door and the belt run in this process on the stand-in base; `gh` is a stand-in script, so
//! no test reaches the network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event or a file.
const WAIT: Duration = Duration::from_secs(60);

/// `api user` answers `user.json`; the Issues are `issue-1.json` alone, by account 1 and never
/// edited, with one comment `C1` that was edited; its edits are `edits.json`. While `hold` is
/// there `issue list` waits, and `reached` says so.
const STAND_IN: &str = r#"#!/bin/sh
d="$FAKE_GH_DIR"
case "$1 $2" in
  "issue list")
    if [ -e "$d/hold" ]; then
      : > "$d/reached"
      n=0
      while [ -e "$d/hold" ] && [ $n -lt 1200 ]; do sleep 0.05; n=$((n+1)); done
    fi
    case "$*" in
      *"--state open"*) printf '[%s]\n' "$(cat "$d/issue-1.json")" ;;
      *) echo '[]' ;;
    esac ;;
  "issue view") cat "$d/issue-1.json" ;;
  "pr list") echo '[]' ;;
  "api --hostname") cat "$d/user.json" ;;
  "api graphql")
    case "$*" in
      *"ids[]="*) printf '{"data":{"nodes":[%s]}}\n' "$(cat "$d/edits.json")" ;;
      *) printf '{"data":{"repository":{"i0":%s}}}\n' "$(cat "$d/who.json")" ;;
    esac ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn init() -> PathBuf {
    INIT.call_once(|| {
        common::makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        common::exe::write(&root.join("gh"), STAND_IN);
        for d in ["answers", "goals", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", root.join("gh"));
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    answers: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    belt: Belt,
    /// The last field: fields drop in order, and `belt` stops before the next case begins.
    _one: MutexGuard<'static, ()>,
}

/// A whole history of edits by accounts `by`.
fn edits(by: &[i64]) -> Value {
    let nodes: Vec<Value> = by
        .iter()
        .map(|id| json!({"editor": {"__typename": "User", "databaseId": id}}))
        .collect();
    json!({"totalCount": nodes.len(), "pageInfo": {"hasNextPage": false}, "nodes": nodes})
}

impl Org {
    fn new() -> Org {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let root = init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let org = Org {
            _one: one,
            _tmp: tmp,
            answers: root.join("answers"),
            door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
            w: StateWriter::open(&db).unwrap(),
            person,
            secretary,
            belt: Belt::from_env(root.join("repos")),
        };
        org.account(1);
        org.put(
            "issue-1.json",
            json!({"number": 1, "title": "One", "body": "THE TEXT", "state": "OPEN", "labels": [],
                   "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
                   "updatedAt": "2026-11-01T00:00:00Z",
                   "comments": [{"id": "C1", "author": {"login": "someone"}, "body": "WORDS",
                                 "createdAt": "2026-11-01T00:00:00Z"}]}),
        );
        org.put(
            "who.json",
            json!({"number": 1, "author": {"__typename": "User", "databaseId": 1},
                   "lastEditedAt": null, "userContentEdits": edits(&[]),
                   "timelineItems": edits(&[]),
                   "comments": {"nodes": [
                       {"id": "C1", "author": {"__typename": "User", "databaseId": 1},
                        "lastEditedAt": "2026-12-01T00:00:00Z"}]}}),
        );
        org.edits(json!("2026-12-01T00:00:00Z"), &[1]);
        org
    }

    fn put(&self, name: &str, v: Value) {
        std::fs::write(self.answers.join(name), v.to_string()).unwrap();
    }

    fn account(&self, id: i64) {
        self.put("user.json", json!({"id": id, "type": "User"}));
    }

    /// What GitHub answers of the comment when it is asked for its edits.
    fn edits(&self, at: Value, by: &[i64]) {
        self.put(
            "edits.json",
            json!({"id": "C1", "lastEditedAt": at, "userContentEdits": edits(by)}),
        );
    }

    fn propose(&self) -> i64 {
        self.door
            .handle(
                Some(&self.secretary),
                "range",
                json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                       "budget_tasks": 1, "brief_head": "The brief head."}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    fn dispatch(&self, task: &str) -> Value {
        self.door
            .handle(
                Some(&self.secretary),
                "dispatch",
                json!({"kind": "code", "task_id": task, "title": "fix", "project": "p",
                       "brief": "The brief.", "issue": 1}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("dispatch {task}: {e:?}"))
    }

    fn brief(&self, task: &str) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT l.brief FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn recorded(&self) -> Vec<i64> {
        self.w
            .conn()
            .prepare(
                "SELECT json_extract(payload_json, '$.id') FROM events
                 WHERE kind = 'github_account_recorded' ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The newest complete read.
    fn read(&self) -> Option<i64> {
        self.w
            .conn()
            .query_row(
                "SELECT id FROM events WHERE kind = 'range_read'
                   AND json_extract(payload_json, '$.complete') = 1 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    /// The belt's passes run until `done`.
    fn until(&mut self, what: &str, done: impl Fn(&Org) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < WAIT, "watchdog: {what}");
            self.belt
                .pass(&self.w)
                .unwrap_or_else(|e| panic!("pass: {e:?}"));
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn the_account_a_read_found_first_stands_while_that_read_goes_on() {
    let mut org = Org::new();
    let _ = std::fs::remove_file(org.answers.join("reached"));
    org.put("hold", json!(""));
    org.propose();
    org.until("the read is held", |o| o.answers.join("reached").exists());
    assert_eq!(org.recorded(), [1], "recorded before the Issues are read");
    // `gh` signs in as another account while the read is held.
    org.account(2);
    let answer = org.dispatch("one");
    assert_eq!(answer["issue_text"], json!("read"), "{answer}");
    assert_eq!(org.recorded(), [1]);
    std::fs::remove_file(org.answers.join("hold")).unwrap();
    org.until("a complete read", |o| o.read().is_some());
    assert_eq!(org.recorded(), [1]);
}

#[test]
fn a_comment_known_as_edited_whose_edits_are_not_is_left_out() {
    let org = Org::new();
    org.dispatch("known");
    assert!(org.brief("known").contains("WORDS"), "by account 1 alone");
    org.edits(json!("2026-12-01T00:00:01Z"), &[1, 1]);
    org.dispatch("later");
    assert!(org.brief("later").contains("WORDS"), "edited once more");
    for (task, at, by) in [
        ("none", Value::Null, &[] as &[i64]),
        ("earlier", json!("2026-11-30T23:59:59Z"), &[1]),
    ] {
        org.edits(at, by);
        org.dispatch(task);
        let brief = org.brief(task);
        assert!(brief.contains("THE TEXT"), "{task}: {brief}");
        assert!(!brief.contains("WORDS"), "{task}: {brief}");
        assert!(brief.contains("Comments left out: 1"), "{task}: {brief}");
    }
}

#[test]
fn only_the_person_is_told_that_an_approval_is_stale() {
    let mut org = Org::new();
    let id = org.propose();
    org.until("a complete read", |o| o.read().is_some());
    let read = org.read().unwrap();
    org.door
        .handle(
            Some(&org.person),
            "config",
            json!({"action": "set", "key": "issue_authors", "project": "p", "value": "1,2"}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("issue_authors: {e:?}"));
    let approve = json!({"action": "approve", "id": id, "read": read,
                         "approval_mode": makiba::daemon::gate::merge_approval_mode()});
    for (key, kind, tool) in [
        (&org.secretary, ErrorKind::Denied, true),
        (&org.person, ErrorKind::Stale, false),
    ] {
        let e = org
            .door
            .handle(Some(key), "range", approve.clone(), None, tool)
            .unwrap_err();
        assert_eq!(e.kind, kind, "{e:?}");
    }
}
