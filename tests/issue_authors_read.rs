//! Issue 2884, the part "the author of an Issue is part of what a range reads": the text of an
//! Issue, of a comment and of an Issue named by another goes into a worker's brief only when its
//! author and everyone who edited it are accounts the project takes text from. Those are the
//! setting `issue_authors`, or while it was never set the one account makibad recorded as its
//! own. The numbers of the sections below are the design's cases.
//!
//! The door and the belt run in this process on the stand-in base. `gh` is a stand-in script that
//! answers from files and logs each call with all its arguments, so no test reaches the network.
//! The cases run one at a time: they share that log. Only
//! `a_start_whose_check_fails_opens_no_door` starts the real `makiba daemon`, whose door listens
//! on a local port.

// source-scan: yes

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event or a file.
const WAIT: Duration = Duration::from_secs(60);
const WHY: &str = "author (not one the project takes Issues from)";
const LONG_AGO: &str = "2026-11-01T00:00:00Z";
/// After every approval of these tests.
const LATER: &str = "2099-01-01T00:00:00Z";
/// The account of `gh`, and another.
const ME: i64 = 1;
const OTHER: i64 = 2;

/// Every call is a line of `calls`, its arguments ended by \037. `issue list --state open`:
/// `issue-open.json`; `issue view <n>`: `issue-<n>.json`; every other list is empty. `api user`:
/// `user.json`. `api graphql` with Issue numbers: each one's `who-<n>.json`; with ids: each one's
/// `edits-<id>.json`. A file `hold-<what>` holds an answer until it is gone, and `reached` says
/// that one is held; `fail-graphql` refuses. Anything else is refused.
const STAND_IN: &str = r#"#!/bin/sh
d="$FAKE_GH_DIR"
{ printf '%s\037' "$@"; echo; } >> "$d/calls"
hold() {
  [ -e "$d/hold-$1" ] || return 0
  : > "$d/reached"
  n=0
  while [ -e "$d/hold-$1" ] && [ $n -lt 1200 ]; do sleep 0.05; n=$((n+1)); done
}
case "$1 $2" in
  "issue list")
    hold list
    case "$*" in *"--state open"*) cat "$d/issue-open.json" ;; *) echo '[]' ;; esac ;;
  "issue view")
    if [ -e "$d/issue-$3.json" ]; then cat "$d/issue-$3.json"; else echo "not found" >&2; exit 1; fi ;;
  "pr list") echo '[]' ;;
  "api --hostname")
    [ "$3 $4" = "github.com user" ] || { echo "unexpected call: $*" >&2; exit 2; }
    if [ -e "$d/user.json" ]; then cat "$d/user.json"; else echo "no account" >&2; exit 1; fi ;;
  "api graphql")
    hold graphql
    [ ! -e "$d/fail-graphql" ] || { echo "gh: no answer" >&2; exit 1; }
    out=; nodes=
    for a; do
      case "$a" in
        n[0-9]*=*)
          k=${a%%=*}; f="$d/who-${a#*=}.json"
          [ -e "$f" ] || { echo "gh: Could not resolve to an issue or pull request with the number of ${a#*=}." >&2; exit 1; }
          out="$out${out:+,}\"i${k#n}\":$(cat "$f")" ;;
        "ids[]="*)
          f="$d/edits-${a#*=}.json"
          if [ -e "$f" ]; then v=$(cat "$f"); else v=null; fi
          nodes="$nodes${nodes:+,}$v" ;;
      esac
    done
    if [ -n "$nodes" ]; then printf '%s\n' "{\"data\":{\"nodes\":[$nodes]}}"
    else printf '%s\n' "{\"data\":{\"repository\":{$out}}}"; fi ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The folder the tests share: the stand-in, its answers, the goal ledgers and the workplaces.
fn init() -> PathBuf {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["answers", "goals/o", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "20");
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn user(id: i64) -> Value {
    json!({"__typename": "User", "databaseId": id})
}

/// A history that came whole.
fn whole(nodes: Vec<Value>) -> Value {
    json!({"totalCount": nodes.len(), "pageInfo": {"hasNextPage": false}, "nodes": nodes})
}

/// A whole history of edits, one by each of `editors`.
fn edits(editors: &[Value]) -> Value {
    whole(editors.iter().map(|e| json!({"editor": e})).collect())
}

fn renames(actors: &[Value]) -> Value {
    whole(actors.iter().map(|a| json!({"actor": a})).collect())
}

/// Mark `who`'s body as edited by `editors`.
fn edited(who: &mut Value, editors: &[Value]) {
    who["lastEditedAt"] = json!("2026-12-01T00:00:00Z");
    who["userContentEdits"] = edits(editors);
}

struct Org {
    tmp: tempfile::TempDir,
    answers: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
    belt: RefCell<Belt>,
    /// Each Issue: what `gh issue` answers of it, and who wrote it.
    issues: RefCell<BTreeMap<i64, (Value, Value)>>,
    /// The last field: fields drop in order, and `belt` stops before the next case begins.
    _one: MutexGuard<'static, ()>,
}

impl Org {
    fn new(slug: &str) -> Org {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let root = init();
        let answers = root.join("answers");
        std::fs::remove_dir_all(&answers).unwrap();
        std::fs::create_dir_all(&answers).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let org = Org {
            _one: one,
            answers,
            slug: slug.into(),
            w: StateWriter::open(&db).unwrap(),
            door,
            person,
            operator,
            secretary,
            belt: RefCell::new(Belt::from_env(root.join("repos"))),
            issues: RefCell::default(),
            tmp,
        };
        org.account(Some(ME));
        org.save();
        org
    }

    // ---- GitHub ----

    /// The account `gh` is signed in with, or none it can name.
    fn account(&self, id: Option<i64>) {
        let f = self.answers.join("user.json");
        match id {
            Some(id) => std::fs::write(f, json!({"id": id, "type": "User"}).to_string()).unwrap(),
            None => std::fs::remove_file(f).unwrap(),
        }
    }

    /// Open Issue `n`, written by `ME` and never edited.
    fn put(&self, n: i64, body: &str) {
        self.issues.borrow_mut().insert(
            n,
            (
                json!({"number": n, "title": format!("Title {n}"), "body": body, "state": "OPEN",
                       "labels": [{"name": "bug"}], "milestone": null, "comments": [],
                       "createdAt": LONG_AGO, "updatedAt": LONG_AGO}),
                json!({"number": n, "author": user(ME), "lastEditedAt": null,
                       "userContentEdits": whole(vec![]), "timelineItems": whole(vec![]),
                       "comments": {"nodes": []}}),
            ),
        );
        self.save();
    }

    /// Change what GitHub has of Issue `n`: the Issue, and who wrote it.
    fn change(&self, n: i64, f: impl FnOnce(&mut Value, &mut Value)) {
        let mut all = self.issues.borrow_mut();
        let (issue, who) = all.get_mut(&n).unwrap();
        f(issue, who);
        drop(all);
        self.save();
    }

    /// A comment on Issue `n` by `author`, with `history` when it was edited.
    fn comment(&self, n: i64, id: &str, body: &str, author: Value, history: Option<Value>) {
        let at = history.as_ref().map(|_| "2026-12-01T00:00:00Z");
        self.change(n, |issue, who| {
            issue["comments"].as_array_mut().unwrap().push(
                json!({"id": id, "author": {"login": "someone"}, "body": body,
                       "createdAt": LONG_AGO}),
            );
            who["comments"]["nodes"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id": id, "author": author, "lastEditedAt": at}));
        });
        if let Some(h) = history {
            self.edits_of(
                id,
                json!({"id": id, "lastEditedAt": at, "userContentEdits": h}),
            );
        }
    }

    fn edits_of(&self, comment: &str, v: Value) {
        std::fs::write(
            self.answers.join(format!("edits-{comment}.json")),
            v.to_string(),
        )
        .unwrap();
    }

    fn save(&self) {
        let all = self.issues.borrow();
        let mut open = Vec::new();
        for (n, (issue, who)) in all.iter() {
            if issue["state"] == "OPEN" {
                open.push(issue.clone());
            }
            for (what, v) in [("issue", issue), ("who", who)] {
                std::fs::write(self.answers.join(format!("{what}-{n}.json")), v.to_string())
                    .unwrap();
            }
        }
        std::fs::write(
            self.answers.join("issue-open.json"),
            json!(open).to_string(),
        )
        .unwrap();
    }

    fn hold(&self, what: &str) {
        let _ = std::fs::remove_file(self.answers.join("reached"));
        std::fs::write(self.answers.join(format!("hold-{what}")), "").unwrap();
    }

    fn release(&self, what: &str) {
        std::fs::remove_file(self.answers.join(format!("hold-{what}"))).unwrap();
    }

    fn is_held(&self) -> bool {
        self.answers.join("reached").exists()
    }

    /// Every call `gh` got, each its arguments.
    fn calls(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.answers.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let mut args: Vec<String> = l.split('\u{1f}').map(String::from).collect();
                args.pop();
                args
            })
            .collect()
    }

    // ---- the door and the records ----

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        // The person is no agent: `config` is not among the agents' tools.
        self.door
            .handle(Some(key), verb, args, None, key != self.person)
    }

    fn set_authors(&self, value: &str) -> Value {
        self.call(&self.person, "config", authors_args(&self.slug, value))
            .unwrap_or_else(|e| panic!("issue_authors {value}: {e:?}"))
    }

    fn event(&self, kind: &str, task: Option<&str>, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: task,
                ..Default::default()
            })
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn events(&self, kind: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM events WHERE kind = '{kind}'"
        ))
    }

    /// How many messages to the secretary hold `words`.
    fn told(&self, words: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'secretary'
                   AND instr(body, ?1) > 0",
                [words],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn newest(&self) -> i64 {
        self.count("SELECT coalesce(max(id), 0) FROM events")
    }

    /// A dispatch of task `task`, naming Issue `issue` when one is given.
    fn dispatch(&self, task: &str, issue: Option<i64>) -> Result<Value, DoorError> {
        self.call(
            &self.secretary,
            "dispatch",
            dispatch_args(&self.slug, task, issue),
        )
    }

    fn is_run(&self, task: &str) -> bool {
        self.w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1)",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn brief(&self, task: &str) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT l.brief FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id LIMIT 1",
                [task],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("no brief of {task}: {e}"))
    }

    // ---- ranges ----

    /// A proposed range, one task at once unless `more` says otherwise.
    fn propose(&self, key: &str, more: Value) -> i64 {
        let mut args = json!({"action": "propose", "project": self.slug, "issues": [],
                              "at_once": 1, "budget_tasks": 9, "brief_head": "The brief head."});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.call(key, "range", args.clone())
            .unwrap_or_else(|e| panic!("propose {args}: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    fn range(&self, more: Value) -> i64 {
        self.propose(&self.secretary, more)
    }

    fn approve_on(&self, id: i64, read: i64) -> Result<Value, DoorError> {
        self.call(&self.person, "range", approve_args(id, read))
    }

    /// The person approves range `id` on a read made now.
    fn approve(&self, id: i64) {
        let read = self.read(id, 0);
        self.approve_on(id, read)
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"));
    }

    fn pass(&self) {
        self.belt
            .borrow_mut()
            .pass(&self.w)
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    /// The belt's passes run until `done` answers.
    fn until<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = done() {
                return v;
            }
            assert!(start.elapsed() < WAIT, "watchdog: {what}");
            self.pass();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The newest read of range `id` begun after event `after`, complete or failed as `complete`.
    fn read_after(&self, id: i64, after: i64, complete: bool) -> Option<(i64, Value)> {
        self.w
            .conn()
            .query_row(
                "SELECT id, payload_json FROM events WHERE kind = 'range_read'
                   AND json_extract(payload_json, '$.range_id') = ?1 AND id > ?2
                   AND json_extract(payload_json, '$.complete') = ?3
                 ORDER BY id DESC LIMIT 1",
                params![id, after, complete],
                |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .unwrap()
            .map(|(id, p)| (id, serde_json::from_str(&p).unwrap()))
    }

    /// The belt's passes run until range `id` has a complete read newer than event `after`.
    fn read(&self, id: i64, after: i64) -> i64 {
        self.until("a complete read", || self.read_after(id, after, true))
            .0
    }

    fn failed_read(&self, id: i64, after: i64) -> Value {
        self.until("a failed read", || self.read_after(id, after, false))
            .1
    }

    /// Two complete reads more: the second began after everything changed before this call.
    fn read_again(&self, id: i64) -> i64 {
        let first = self.read(id, self.newest());
        self.read(id, first)
    }

    /// Why range `id`'s newest read leaves Issue `n` out; `Some("")` when it is admitted, `None`
    /// when it is not in the range.
    fn why(&self, id: i64, n: i64) -> Option<String> {
        self.w
            .conn()
            .query_row(
                "SELECT CASE admitted WHEN 1 THEN '' ELSE left_out_why END
                 FROM range_candidates WHERE range_id = ?1 AND issue = ?2",
                [id, n],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    fn until_dispatched(&self, id: i64, n: i64) -> String {
        let task = format!("r{id}-{n}");
        self.until(&format!("{task} dispatched"), || {
            self.is_run(&task).then_some(())
        });
        task
    }

    fn complete(&self, task: &str) {
        self.w
            .conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
                [task],
            )
            .unwrap();
    }

    fn fill(&self) -> Vec<String> {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"))
    }

    // ---- a start of makibad ----

    /// `makibad` starts on this state in this process, without a door; once it follows its base
    /// it is stopped. The start's error, when it fails.
    fn start(&self) -> Result<(), String> {
        let before = self.events("base_resynced");
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.tmp.path().to_path_buf(), stop.clone());
        let d = std::thread::spawn(move || {
            makibad::run_until(&dir, &|| -> Box<dyn Base> { Box::new(Stub::new()) }, flag)
        });
        let start = Instant::now();
        while !d.is_finished() && self.events("base_resynced") == before {
            assert!(start.elapsed() < WAIT, "watchdog: makibad did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::SeqCst);
        d.join().unwrap()
    }

    /// A complete read of range `id` as an older makibad wrote it, with Issues `ns` admitted.
    fn old_read(&self, id: i64, ns: &[i64]) {
        let activation: Option<i64> = self
            .w
            .conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_approved'
                   AND json_extract(payload_json, '$.range_id') = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let read = self.event(
            "range_read",
            None,
            json!({"range_id": id, "complete": true, "through": self.newest(),
                   "activation": activation, "repo": format!("o/{}", self.slug)}),
        );
        self.w
            .conn()
            .execute("DELETE FROM range_candidates WHERE range_id = ?1", [id])
            .unwrap();
        for (pos, n) in ns.iter().enumerate() {
            self.w
                .conn()
                .execute(
                    "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                                   admitted)
                     VALUES (?1, ?2, ?3, ?4, 'Old title', 'Old text.', 1)",
                    params![id, read, pos as i64, n],
                )
                .unwrap();
        }
    }

    /// Range `id` made active as an approval makes it, with no read of its own.
    fn activate(&self, id: i64) {
        self.w
            .conn()
            .execute(
                "UPDATE ranges SET status = 'active', approved_by = 'person',
                   approved_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                [id],
            )
            .unwrap();
        self.event("range_approved", None, json!({"range_id": id}));
    }
}

fn authors_args(slug: &str, value: &str) -> Value {
    json!({"action": "set", "key": "issue_authors", "project": slug, "value": value})
}

fn dispatch_args(slug: &str, task: &str, issue: Option<i64>) -> Value {
    let mut args = json!({"kind": "code", "task_id": task, "title": "fix", "project": slug,
                          "brief": "Secretary brief."});
    if let Some(n) = issue {
        args["issue"] = json!(n);
    }
    args
}

fn approve_args(id: i64, read: i64) -> Value {
    json!({"action": "approve", "id": id, "read": read,
           "approval_mode": makiba::daemon::gate::merge_approval_mode()})
}

#[track_caller]
fn refused(r: Result<Value, DoorError>, kind: ErrorKind, words: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, kind, "{e:?}");
            assert!(e.message.contains(words), "{words:?}: {e:?}");
        }
        Ok(v) => panic!("not refused ({words}): {v}"),
    }
}

fn left_out() -> Option<String> {
    Some(WHY.to_string())
}

fn admitted() -> Option<String> {
    Some(String::new())
}

// ---- 1. Every way an Issue comes into a range ---------------------------------------------------

#[test]
fn a_range_takes_only_issues_by_the_accounts_of_the_project() {
    let org = Org::new("ways");
    org.put(1, "By me.");
    org.put(2, "SECRET WORDS");
    org.change(2, |issue, who| {
        issue["title"] = json!("SECRET TITLE");
        who["author"] = user(OTHER);
    });
    for more in [json!({"takes": "label:bug"}), json!({"issues": [1, 2]})] {
        let id = org.range(more.clone());
        org.read(id, 0);
        assert_eq!(org.why(id, 1), admitted(), "{more}");
        assert_eq!(org.why(id, 2), left_out(), "{more}");
    }
    // Neither its title nor its body is kept.
    for sql in [
        "SELECT count(*) FROM range_candidates WHERE title || body LIKE '%SECRET%'",
        "SELECT count(*) FROM events WHERE payload_json LIKE '%SECRET%'",
    ] {
        assert_eq!(org.count(sql), 0, "{sql}");
    }

    // A triage lane.
    std::fs::write(
        init().join("goals/o/ways.md"),
        "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n",
    )
    .unwrap();
    for n in [1, 2] {
        org.change(n, |i, _| {
            i["body"] = json!("Do it.\n\n## Goal clause\n\n- G1\n")
        });
    }
    let lane = org.propose(&org.person, json!({"lane": "triage"}));
    org.read(lane, 0);
    assert_eq!(org.why(lane, 1), admitted());
    assert_eq!(org.why(lane, 2), left_out());
}

#[test]
fn a_follow_up_is_not_taken_through_an_issue_by_another_account() {
    let org = Org::new("follow");
    org.put(1, "The first.");
    org.change(1, |i, _| i["labels"] = json!([{"name": "now"}]));
    let id = org.range(json!({"takes": "label:now", "follow_ups": "inside"}));
    org.approve(id);
    org.until_dispatched(id, 1);
    for (n, of) in [(3, 1), (4, 3), (5, 1), (6, 5)] {
        org.put(n, &format!("Follow-up of #{of}"));
        org.change(n, |i, _| {
            i["createdAt"] = json!(LATER);
            i["labels"] = json!([]);
        });
    }
    org.change(3, |_, who| who["author"] = user(OTHER));
    org.read_again(id);
    assert_eq!(org.why(id, 3), left_out(), "a follow-up by another account");
    assert_eq!(org.why(id, 4), None, "taken through #3");
    assert_eq!(org.why(id, 5), admitted());
    assert_eq!(org.why(id, 6), admitted());

    // The first, dispatched and closed: its follow-up is the range's while its text is trusted.
    org.change(1, |i, _| i["state"] = json!("CLOSED"));
    org.put(7, "Follow-up of #1");
    org.change(7, |i, _| {
        i["createdAt"] = json!(LATER);
        i["labels"] = json!([]);
    });
    org.read_again(id);
    assert_eq!(org.why(id, 7), admitted(), "#1 is trusted");
    org.change(1, |_, who| edited(who, &[user(OTHER)]));
    org.read_again(id);
    assert_eq!(org.why(id, 7), None, "#1 is edited by another account");
}

// ---- 2. Who an author is ------------------------------------------------------------------------

#[test]
fn an_account_is_known_by_its_number_and_type() {
    let org = Org::new("actors");
    let actors = [
        user(ME),
        Value::Null,
        json!({"__typename": "Bot", "databaseId": ME}),
        json!({"__typename": "User", "login": "me", "databaseId": OTHER}),
        json!({"__typename": "User"}),
        json!({"databaseId": ME}),
    ];
    for (n, actor) in (1..).zip(&actors) {
        org.put(n, "Text.");
        org.change(n, |_, who| who["author"] = actor.clone());
    }
    let id = org.range(json!({"takes": "label:bug"}));
    org.read(id, 0);
    assert_eq!(org.why(id, 1), admitted());
    for n in 2..=actors.len() as i64 {
        assert_eq!(org.why(id, n), left_out(), "{}", actors[n as usize - 1]);
    }
}

// ---- 3. Edits and renames -----------------------------------------------------------------------

#[test]
fn an_edit_by_another_account_leaves_an_issue_out_at_the_next_read() {
    let org = Org::new("edits");
    for n in 1..=9 {
        org.put(n, "Text.");
    }
    let bad = |n: i64, by: Value| {
        if n % 2 == 0 {
            org.change(n, |_, who| edited(who, &[user(ME), by]));
        } else {
            org.change(n, |_, who| who["timelineItems"] = renames(&[user(ME), by]));
        }
    };
    bad(2, user(OTHER));
    bad(3, user(OTHER));
    bad(4, Value::Null);
    bad(5, Value::Null);
    org.change(9, |_, who| {
        edited(who, &[user(ME)]);
        who["timelineItems"] = renames(&[user(ME)]);
    });
    let id = org.range(json!({"issues": [1, 2, 3, 4, 5, 6, 7, 8, 9]}));
    org.approve(id);
    for n in 2..=5 {
        assert_eq!(org.why(id, n), left_out(), "#{n} before the approval");
    }
    for n in 6..=9 {
        assert_eq!(org.why(id, n), admitted(), "#{n}");
    }
    let task = org.until_dispatched(id, 1);
    // After the approval, before they are started.
    bad(6, user(OTHER));
    bad(7, user(OTHER));
    bad(8, Value::Null);
    org.read_again(id);
    for n in 6..=8 {
        assert_eq!(org.why(id, n), left_out(), "#{n} after the approval");
    }
    org.complete(&task);
    org.until_dispatched(id, 9);
    for n in 2..=8 {
        assert!(!org.is_run(&format!("r{id}-{n}")), "#{n} was started");
    }
}

#[test]
fn a_brief_carries_the_text_the_authors_were_asked_of() {
    let org = Org::new("between");
    org.put(1, "The first text.");
    let id = org.range(json!({"issues": [1]}));
    org.approve(id);
    org.hold("graphql");
    org.until("the authors are asked", || org.is_held().then_some(()));
    org.change(1, |issue, who| {
        issue["body"] = json!("The second text.");
        edited(who, &[user(ME)]);
    });
    org.release("graphql");
    let brief = {
        let task = org.until_dispatched(id, 1);
        org.brief(&task)
    };
    assert!(brief.contains("The first text."), "{brief}");
}

// ---- 4. Comments --------------------------------------------------------------------------------

#[test]
fn a_comment_by_another_account_is_left_out_and_counted() {
    let org = Org::new("comments");
    org.put(1, "Text.");
    org.comment(1, "C1", "GOOD ONE", user(ME), None);
    org.comment(1, "C2", "BAD ONE", user(OTHER), None);
    org.comment(1, "C3", "BAD TWO", user(ME), Some(edits(&[user(OTHER)])));
    org.comment(1, "C4", "GOOD TWO", user(ME), Some(edits(&[user(ME)])));
    // One GitHub does not name with the authors, as one made between the two reads.
    org.comment(1, "C5", "BAD THREE", user(ME), None);
    org.change(1, |_, who| {
        who["comments"]["nodes"].as_array_mut().unwrap().pop();
    });
    let id = org.range(json!({"issues": [1]}));
    org.approve(id);
    let task = org.until_dispatched(id, 1);
    org.dispatch("one", Some(1)).unwrap();
    for task in [task.as_str(), "one"] {
        let brief = org.brief(task);
        assert!(
            brief.contains("GOOD ONE") && brief.contains("GOOD TWO"),
            "{brief}"
        );
        assert!(!brief.contains("BAD"), "{brief}");
        assert!(brief.contains("Comments left out: 3"), "{brief}");
    }
}

// ---- 5. and 6. Named Issues, and a dispatch -----------------------------------------------------

#[test]
fn a_named_issue_by_another_account_is_named_without_its_text() {
    let org = Org::new("named");
    org.put(1, "See #8 and #9, and #10.");
    for n in [8, 9, 10] {
        org.put(n, &format!("TEXT OF {n}"));
        org.change(n, |i, _| i["title"] = json!(format!("TITLE OF {n}")));
    }
    org.change(8, |_, who| who["author"] = user(OTHER));
    // #10 is closed: it is read by itself.
    org.change(10, |i, who| {
        i["state"] = json!("CLOSED");
        edited(who, &[Value::Null]);
    });
    let id = org.range(json!({"issues": [1]}));
    org.approve(id);
    let task = org.until_dispatched(id, 1);
    org.dispatch("one", Some(1)).unwrap();
    for task in [task.as_str(), "one"] {
        let brief = org.brief(task);
        assert!(brief.contains("TEXT OF 9"), "{brief}");
        for n in [8, 10] {
            assert!(!brief.contains(&format!("TEXT OF {n}")), "{brief}");
            assert!(!brief.contains(&format!("TITLE OF {n}")), "{brief}");
            assert!(brief.contains(&format!("#{n}")), "{brief}");
        }
        assert!(
            brief.contains("not only by accounts the project takes text from"),
            "{brief}"
        );
    }
}

#[test]
fn a_dispatch_of_an_issue_by_another_account_is_refused() {
    let org = Org::new("refused");
    org.put(1, "Text.");
    org.put(2, "Text.");
    org.change(2, |_, who| who["author"] = user(OTHER));
    refused(
        org.dispatch("two", Some(2)),
        ErrorKind::Conflict,
        "issue_authors",
    );
    assert!(!org.is_run("two"));
    org.dispatch("one", Some(1)).unwrap();
    assert!(org.brief("one").contains("Title 1"));
    org.dispatch("two", None).unwrap();
}

// ---- 7. The setting -----------------------------------------------------------------------------

#[test]
fn the_person_sets_the_accounts_and_older_reads_start_nothing() {
    let org = Org::new("setting");
    for n in [1, 2, 3] {
        org.put(n, "Text.");
    }
    org.change(3, |_, who| who["author"] = user(OTHER));
    for key in [&org.operator, &org.secretary] {
        refused(
            org.call(key, "config", authors_args("setting", "1")),
            ErrorKind::Denied,
            "",
        );
    }
    for bad in ["", "0", "-1", "+1", "me", "1,,2", "1.5"] {
        refused(
            org.call(&org.person, "config", authors_args("setting", bad)),
            ErrorKind::Usage,
            "",
        );
    }
    assert_eq!(org.events("config_set"), 0);

    let id = org.range(json!({"issues": [1, 2, 3]}));
    org.approve(id);
    let task = org.until_dispatched(id, 1);
    org.read_again(id);
    assert_eq!(org.why(id, 2), admitted());
    assert_eq!(org.why(id, 3), left_out());

    // The whole list: the account of `gh` is out of it, and the answer says so.
    let v = org.set_authors("2");
    assert!(
        v["warning"].as_str().unwrap().contains("own account (1)"),
        "{v}"
    );
    assert!(v["applies"].as_str().unwrap().starts_with("at once"), "{v}");
    assert_eq!(org.told("issue_authors of project setting"), 1);
    let set = org.newest();
    org.complete(&task);
    assert_eq!(
        org.fill(),
        Vec::<String>::new(),
        "a read before the setting"
    );
    // A new read is due at once.
    org.read(id, set);
    assert_eq!(org.why(id, 2), left_out());
    org.until_dispatched(id, 3);
    assert!(!org.is_run(&format!("r{id}-2")));

    let v = org.set_authors(" 2, 1 ");
    assert_eq!(v["warning"], Value::Null, "{v}");
    let got = org
        .call(
            &org.person,
            "config",
            json!({"action": "get", "key": "issue_authors", "project": "setting"}),
        )
        .unwrap();
    assert_eq!(got["value"], "1,2", "{got}");
    assert_eq!(got["recorded_account"], ME, "{got}");
}

#[test]
fn an_approval_on_a_read_older_than_the_setting_is_stale() {
    let org = Org::new("stale");
    org.put(1, "Text.");
    org.put(2, "Text.");
    org.change(2, |_, who| who["author"] = user(OTHER));
    let id = org.range(json!({"issues": [1, 2]}));
    let read = org.read(id, 0);
    org.set_authors("1,2");
    refused(org.approve_on(id, read), ErrorKind::Stale, "issue_authors");

    // Set while GitHub is asked which Issues are closed.
    let read = org.read(id, read);
    assert_eq!(org.why(id, 2), admitted());
    org.hold("list");
    let approved = std::thread::scope(|s| {
        let (door, person) = (&org.door, org.person.clone());
        let asked = s
            .spawn(move || door.handle(Some(&person), "range", approve_args(id, read), None, true));
        let start = Instant::now();
        while !org.is_held() && !asked.is_finished() {
            assert!(
                start.elapsed() < WAIT,
                "watchdog: the approval asked nothing"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        org.set_authors("2,1,3");
        org.release("list");
        asked.join().unwrap()
    });
    refused(approved, ErrorKind::Stale, "issue_authors");

    let read = org.read(id, read);
    org.approve_on(id, read).unwrap();
}

// ---- 8. What a design-only task waits for -------------------------------------------------------

#[test]
fn a_wait_is_not_extended_by_a_body_another_account_edited() {
    let org = Org::new("waits");
    org.put(1, "The base.");
    org.put(2, "Depends on #1");
    let id = org.range(json!({"issues": [1, 2], "at_once": 2, "design_ahead": true}));
    org.approve(id);
    let task = org.until_dispatched(id, 1);
    org.event(
        "pr_opened",
        Some(&task),
        json!({"repo": "o/waits", "pr": 11, "head_oid": "a".repeat(40)}),
    );
    org.until_dispatched(id, 2);
    let waits = || {
        let read = org.read_again(id);
        let p: String = org
            .w
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE id = ?1",
                [read],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str::<Value>(&p).unwrap()["design_waits"]["2"].clone()
    };
    // #7 is closed: its body is read by itself.
    org.put(7, "Another base.");
    org.change(7, |i, _| i["state"] = json!("CLOSED"));
    org.change(2, |i, _| i["body"] = json!("Depends on #1\nDepends on #7"));
    assert_eq!(waits(), json!({"depends_on": [1, 7], "complete": true}));
    org.change(7, |_, who| who["author"] = user(OTHER));
    assert_eq!(waits(), json!({"depends_on": [1, 7], "complete": false}));
    org.change(2, |i, who| {
        i["body"] = json!("Depends on #1\nDepends on #7\nDepends on #8");
        edited(who, &[user(OTHER)]);
    });
    assert_eq!(waits(), json!({"depends_on": [], "complete": false}));
}

// ---- 9. A change while GitHub is asked ----------------------------------------------------------

/// A dispatch of Issue 1 whose question for the authors is held while `meanwhile` runs.
fn held_dispatch(org: &Org, task: &str, meanwhile: impl FnOnce()) -> Result<Value, DoorError> {
    org.hold("graphql");
    std::thread::scope(|s| {
        let (door, key) = (&org.door, org.secretary.clone());
        let args = dispatch_args(&org.slug, task, Some(1));
        let asked = s.spawn(move || door.handle(Some(&key), "dispatch", args, None, true));
        let start = Instant::now();
        while !org.is_held() && !asked.is_finished() {
            assert!(
                start.elapsed() < WAIT,
                "watchdog: the dispatch asked nothing"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        meanwhile();
        org.release("graphql");
        asked.join().unwrap()
    })
}

#[test]
fn a_verdict_counts_only_while_its_accounts_are_in_force() {
    let org = Org::new("verdict");
    org.put(1, "Text.");
    // Another account is recorded while the first dispatch asks.
    let r = held_dispatch(&org, "first", || {
        org.event("github_account_recorded", None, json!({"id": OTHER}));
    });
    refused(r, ErrorKind::Conflict, "changed meanwhile");
    assert!(!org.is_run("first"));

    org.set_authors("1");
    let r = held_dispatch(&org, "second", || {
        org.set_authors("2");
    });
    refused(r, ErrorKind::Conflict, "changed meanwhile");
    assert!(!org.is_run("second"));

    org.set_authors("1");
    let id = org.range(json!({"issues": [1]}));
    org.approve(id);
    org.hold("graphql");
    org.until("the authors are asked", || org.is_held().then_some(()));
    let before = org.newest();
    org.set_authors("1,2");
    org.release("graphql");
    let failed = org.failed_read(id, before);
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("changed meanwhile"),
        "{failed}"
    );
    org.until_dispatched(id, 1);
}

// ---- 10. and 11. A dispatch's time, and one without an Issue ------------------------------------

#[test]
fn a_dispatch_whose_authors_do_not_come_in_time_carries_no_text() {
    let org = Org::new("late");
    org.put(1, "THE TEXT");
    org.hold("graphql");
    org.dispatch("one", Some(1)).unwrap();
    let brief = org.brief("one");
    assert!(
        brief.contains("could not read its text at dispatch"),
        "{brief}"
    );
    assert!(!brief.contains("THE TEXT"), "{brief}");
    org.release("graphql");
}

#[test]
fn a_dispatch_without_an_issue_asks_github_nothing() {
    let org = Org::new("silent");
    org.dispatch("one", None).unwrap();
    assert_eq!(org.calls(), Vec::<Vec<String>>::new());
}

// ---- 12. Old reads, at a start ------------------------------------------------------------------

#[test]
fn a_start_holds_back_the_reads_made_without_authors_once() {
    let org = Org::new("old");
    org.put(1, "Text.");
    let id = org.range(json!({"issues": [1]}));
    let told = || org.told("reads who wrote each Issue and comment");
    // No read yet: nothing to hold back.
    org.hold("list");
    org.start().unwrap();
    assert_eq!((org.events("issue_authors_held"), told()), (0, 0));
    org.old_read(id, &[1]);
    for _ in 0..2 {
        org.start().unwrap();
        assert_eq!((org.events("issue_authors_held"), told()), (1, 1));
    }
    org.old_read(id, &[1]);
    org.start().unwrap();
    assert_eq!((org.events("issue_authors_held"), told()), (2, 2));
    // A read of an ended range counts too, and with no range left no one is told.
    org.w
        .conn()
        .execute("UPDATE ranges SET status = 'ended'", [])
        .unwrap();
    org.old_read(id, &[1]);
    org.start().unwrap();
    assert_eq!((org.events("issue_authors_held"), told()), (3, 2));
    org.release("list");
}

/// Refuse the record that holds back the old reads.
const REFUSE: &str = "CREATE TRIGGER refuse_held BEFORE INSERT ON events
     WHEN NEW.kind = 'issue_authors_held' BEGIN SELECT RAISE(ABORT, 'refused here'); END";

#[test]
fn a_start_that_cannot_hold_back_the_old_reads_fails_and_records_nothing() {
    let org = Org::new("fails");
    org.put(1, "Text.");
    let id = org.range(json!({"issues": [1]}));
    org.old_read(id, &[1]);
    org.hold("list");
    org.w.conn().execute_batch(REFUSE).unwrap();
    let e = org.start().expect_err("the start did not fail");
    assert!(e.contains("refused here"), "{e}");
    assert_eq!(org.events("issue_authors_held"), 0);
    assert_eq!(org.count("SELECT count(*) FROM dispatcher"), 0);
    org.w
        .conn()
        .execute_batch("DROP TRIGGER refuse_held")
        .unwrap();
    org.start().unwrap();
    assert_eq!(org.events("issue_authors_held"), 1);
    org.release("list");
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real `makiba daemon` with its door, on the state of `org`: whether it says its agents'
/// door listens, or ends without.
fn opens_its_door(org: &Org) -> bool {
    let root = org.tmp.path().join("real");
    for d in ["home", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    // not an executable: the run folder, kept to its owner
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(&root);
    c.with(|c| {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", org.tmp.path())
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env("MAKIBA_DOOR", "none")
            .env_remove("MAKIBA_PERSON_KEY")
            .env_remove("MAKIBA_SHARE_DIR");
    });
    let mut d = Daemon(
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    loop {
        let ended = d.0.try_wait().unwrap();
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        if said.contains("the agents' door listens on 127.0.0.1:") {
            return true;
        }
        if let Some(status) = ended {
            assert!(
                said.contains("refused here"),
                "makibad ended ({status}): {said}"
            );
            return false;
        }
        assert!(
            start.elapsed() < WAIT,
            "watchdog: no door and no end: {said}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The one case that needs a local port.
#[test]
fn a_start_whose_check_fails_opens_no_door() {
    let org = Org::new("door");
    org.put(1, "Text.");
    let id = org.range(json!({"issues": [1]}));
    org.old_read(id, &[1]);
    org.hold("list");
    org.w.conn().execute_batch(REFUSE).unwrap();
    assert!(
        !opens_its_door(&org),
        "the door opened though the check failed"
    );
    org.w
        .conn()
        .execute_batch("DROP TRIGGER refuse_held")
        .unwrap();
    assert!(opens_its_door(&org), "no door on a good start");
    assert_eq!(org.events("issue_authors_held"), 1);
    org.release("list");
}

// ---- 13. Every way work starts from a stored read -----------------------------------------------

#[test]
fn no_way_to_start_work_uses_an_old_read() {
    let org = Org::new("paths");
    for n in [1, 2] {
        org.put(n, "New text.");
    }
    // The first range is ready to start its task; the second has spent its budget, and the person
    // is asked about its Issue 2.
    let ready = org.range(json!({"issues": [1]}));
    org.activate(ready);
    let spent = org.propose(&org.person, json!({"issues": [2], "budget_tasks": 1}));
    org.w
        .conn()
        .execute(
            "UPDATE ranges SET issues_json = '[1, 2]' WHERE id = ?1",
            [spent],
        )
        .unwrap();
    org.activate(spent);
    org.w
        .conn()
        .execute("UPDATE ranges SET status = 'paused' WHERE id = ?1", [ready])
        .unwrap();
    org.event(
        "range_read",
        None,
        json!({"range_id": ready, "complete": true, "authors": true, "repo": "o/paths"}),
    );
    org.old_read(spent, &[2]);
    let first = org.fill();
    assert_eq!(first, vec![format!("r{spent}-2")], "the old read is ready");
    org.complete(&first[0]);
    org.old_read(spent, &[1]);
    let yes = || {
        org.event(
            "belt_budget_extended",
            None,
            json!({"range_id": spent, "issue": 1, "pending_id": 1}),
        )
    };
    yes();
    org.old_read(spent, &[1]);
    org.old_read(ready, &[1]);
    org.w
        .conn()
        .execute("UPDATE ranges SET status = 'active' WHERE id = ?1", [ready])
        .unwrap();
    let runs = || org.count("SELECT count(*) FROM runs");

    // During the start no new read comes: its answer is held. The belt's passes run in it.
    org.hold("list");
    org.start().unwrap();
    assert_eq!(runs(), 1, "the start's own passes");
    org.pass();
    assert_eq!(runs(), 1, "the belt's pass");
    // A door request that ends in the fill.
    org.dispatch("other", None).unwrap();
    let before = runs();
    org.call(
        &org.secretary,
        "pending",
        json!({"action": "add", "task": "other", "question": "May I?"}),
    )
    .unwrap();
    assert_eq!(runs(), before, "a door request");
    assert_eq!(
        org.fill(),
        Vec::<String>::new(),
        "the fill, the yes included"
    );
    org.release("list");
    // Each starts once its range has been read again.
    let either = [format!("r{ready}-1"), format!("r{spent}-1")];
    let started = org.until("a task on a new read", || {
        either.iter().find(|t| org.is_run(t)).cloned()
    });
    assert!(org.brief(&started).contains("New text."));
}

/// The rest of the code: `src/`'s text without its tests, by path.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs")
                && p.file_name().is_some_and(|n| n != "tests.rs")
            {
                out.push(p);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            let tests = lines.windows(2).position(|two| {
                two[0].trim() == "#[cfg(test)]"
                    && two[1].contains("mod ")
                    && two[1].trim_end().ends_with('{')
            });
            (
                p.strip_prefix(root).unwrap().display().to_string(),
                lines[..tests.unwrap_or(lines.len())].join("\n"),
            )
        })
        .collect()
}

#[test]
fn work_starts_from_a_read_only_where_the_reads_age_is_asked() {
    let all = sources();
    let with = |what: &str| -> Vec<(String, usize)> {
        all.iter()
            .filter_map(|(p, t)| Some((p.clone(), t.matches(what).count())).filter(|(_, n)| *n > 0))
            .collect()
    };
    let places = |of: &[(&str, usize)]| -> Vec<(String, usize)> {
        of.iter().map(|(p, n)| (p.to_string(), *n)).collect()
    };
    assert_eq!(
        with("INSERT INTO run_launch (")
            .into_iter()
            .map(|(p, _)| p)
            .collect::<Vec<_>>(),
        [
            "src/daemon/belt/fill.rs",
            "src/daemon/door/dispatch_verb.rs",
            "src/daemon/launch.rs"
        ]
    );
    // `dispatch_with`: itself, `dispatch` beside it, and `budget_extended`.
    assert_eq!(
        with("dispatch_with("),
        places(&[("src/daemon/belt/fill.rs", 2), ("src/daemon/belt.rs", 1)])
    );
    // `dispatch` of the belt is called by its `fill`, the door's by its `handle`.
    assert_eq!(
        with(" dispatch(w, "),
        Vec::new(),
        "a call in another form than the two below"
    );
    assert_eq!(
        with("(dispatch(w, agent, "),
        places(&[("src/daemon/belt.rs", 1)])
    );
    assert_eq!(with(" dispatch(&w, "), places(&[("src/daemon/door.rs", 1)]));
    let text = |p: &str| all.iter().find(|(q, _)| q == p).unwrap().1.clone();
    let body_of = |p: &str, f: &str| {
        let t = text(p);
        let at = t.find(f).unwrap_or_else(|| panic!("{f} is not in {p}"));
        let end = t[at..].find("\n}\n").unwrap_or(t.len() - at);
        t[at..at + end].to_string()
    };
    let extended = body_of("src/daemon/belt.rs", "fn budget_extended(");
    assert!(
        extended.contains("dispatch_with(") && extended.contains("fresh_read(w, id)?"),
        "{extended}"
    );
    let fill = body_of("src/daemon/belt.rs", "pub fn fill(");
    assert!(
        fill.contains("(dispatch(w, agent, ") && fill.contains("fresh_read(w, id)?"),
        "{fill}"
    );
    assert!(
        body_of("src/daemon/belt/fill.rs", "fn fresh_read_in(").contains("HOLDS"),
        "a read's age is not asked"
    );
}

// ---- 14. The account ----------------------------------------------------------------------------

#[test]
fn the_account_is_recorded_once_and_its_refused_dispatch_keeps_it() {
    let org = Org::new("account");
    org.put(1, "Text.");
    org.put(2, "Text.");
    org.change(2, |_, who| who["author"] = user(OTHER));
    refused(org.dispatch("two", Some(2)), ErrorKind::Conflict, "");
    let told = || org.told("recorded the GitHub account it is signed in with: id 1.");
    assert_eq!((org.events("github_account_recorded"), told()), (1, 1));
    // `gh` signs in as another account: nothing changes, and it is not asked.
    org.account(Some(OTHER));
    refused(org.dispatch("two", Some(2)), ErrorKind::Conflict, "");
    org.dispatch("one", Some(1)).unwrap();
    assert!(org.brief("one").contains("Title 1"));
    assert_eq!((org.events("github_account_recorded"), told()), (1, 1));
    let asked = org
        .calls()
        .iter()
        .filter(|c| c.last().unwrap() == "user")
        .count();
    assert_eq!(asked, 1);
    // With one recorded, an account that cannot be read stops nothing.
    org.account(None);
    let id = org.range(json!({"issues": [1]}));
    org.read(id, 0);
    assert_eq!(org.why(id, 1), Some("run one".into()));
}

#[test]
fn without_an_account_nothing_starts_from_a_range_and_it_is_told_once() {
    let org = Org::new("nobody");
    org.put(1, "THE TEXT");
    org.account(None);
    let id = org.range(json!({"issues": [1]}));
    let again = || {
        let at = org.event(
            "range_issues_closed",
            None,
            json!({"range_id": id, "issues": [], "reopened": true}),
        );
        org.failed_read(id, at)
    };
    let failed = org.failed_read(id, 0);
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("authors could not be read"),
        "{failed}"
    );
    again();
    let told = || org.told("who wrote its Issues could not be read");
    assert_eq!(told(), 1);
    org.dispatch("one", Some(1)).unwrap();
    let brief = org.brief("one");
    assert!(
        brief.contains("could not read its text at dispatch"),
        "{brief}"
    );
    assert!(!brief.contains("THE TEXT"), "{brief}");

    // A good read ends the episode; the next failure, of the authors, is told again.
    org.account(Some(ME));
    let at = org.event(
        "range_issues_closed",
        None,
        json!({"range_id": id, "issues": [], "reopened": true}),
    );
    org.read(id, at);
    std::fs::write(org.answers.join("fail-graphql"), "").unwrap();
    again();
    again();
    assert_eq!(told(), 2);
}

// ---- 15. The edges of a history -----------------------------------------------------------------

/// Histories by `ME`, each with whether it is trusted; the last two are of a text that was edited.
fn histories(entry: fn(&[Value]) -> Value) -> Vec<(&'static str, Value, bool)> {
    let many = |n: usize| entry(&vec![user(ME); n]);
    let mut no_page = many(2);
    no_page.as_object_mut().unwrap().remove("pageInfo");
    let mut next = many(2);
    next["pageInfo"]["hasNextPage"] = json!(true);
    let mut short = many(2);
    short["totalCount"] = json!(3);
    vec![
        ("99 entries", many(99), true),
        ("100 entries", many(100), false),
        ("an entry of no one", entry(&[user(ME), Value::Null]), false),
        ("no pageInfo", no_page, false),
        ("a next page", next, false),
        ("fewer than counted", short, false),
        ("no history", Value::Null, false),
    ]
}

#[test]
fn a_history_not_known_to_be_whole_is_not_trusted() {
    let org = Org::new("history");
    let mut want: Vec<(String, bool)> = Vec::new();
    let mut add = |what: String, ok: bool, f: &dyn Fn(&mut Value)| {
        let n = want.len() as i64 + 1;
        org.put(n, "Text.");
        org.change(n, |_, who| f(who));
        want.push((what, ok));
    };
    for (what, h, ok) in histories(edits) {
        add(format!("edits, {what}"), ok, &|who| {
            edited(who, &[]);
            who["userContentEdits"] = h.clone();
        });
    }
    for (what, h, ok) in histories(renames) {
        add(format!("renames, {what}"), ok, &|who| {
            who["timelineItems"] = h.clone();
        });
    }
    add("edited, an empty history".into(), false, &|who| {
        edited(who, &[])
    });
    add("no lastEditedAt".into(), false, &|who| {
        who.as_object_mut().unwrap().remove("lastEditedAt");
    });
    let all: Vec<i64> = (1..=want.len() as i64).collect();
    let id = org.range(json!({"issues": all}));
    org.read(id, 0);
    for (n, (what, ok)) in (1..).zip(&want) {
        let why = if *ok { admitted() } else { left_out() };
        assert_eq!(org.why(id, n), why, "{what}");
    }
}

#[test]
fn a_comments_history_not_known_to_be_whole_is_not_trusted() {
    let org = Org::new("chistory");
    org.put(1, "Text.");
    let mut bad = 0;
    let mut words = Vec::new();
    for (k, (what, h, ok)) in histories(edits).into_iter().enumerate() {
        let word = format!("WORDS-{k}-");
        org.comment(1, &format!("C{k}"), &word, user(ME), Some(h));
        bad += i64::from(!ok);
        words.push((word, what, ok));
    }
    org.comment(1, "Cempty", "WORDS-EMPTY", user(ME), Some(edits(&[])));
    words.push(("WORDS-EMPTY".into(), "edited, an empty history", false));
    // Its edits are answered without `lastEditedAt`; the next has none in the first answer, and
    // the edits of the last are not answered at all.
    let good = edits(&[user(ME)]);
    org.comment(1, "Cno", "WORDS-NO", user(ME), Some(good.clone()));
    org.edits_of(
        "Cno",
        json!({"id": "Cno", "userContentEdits": good.clone()}),
    );
    words.push(("WORDS-NO".into(), "no lastEditedAt in its edits", false));
    org.comment(1, "Cnone", "WORDS-ABSENT", user(ME), None);
    org.change(1, |_, who| {
        let last = who["comments"]["nodes"].as_array_mut().unwrap();
        last.last_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("lastEditedAt");
    });
    words.push(("WORDS-ABSENT".into(), "no lastEditedAt", false));
    org.comment(1, "Cgone", "WORDS-GONE", user(ME), Some(good));
    std::fs::remove_file(org.answers.join("edits-Cgone.json")).unwrap();
    words.push(("WORDS-GONE".into(), "no answer of its edits", false));
    bad += 4;
    org.dispatch("one", Some(1)).unwrap();
    let brief = org.brief("one");
    for (word, what, ok) in &words {
        assert_eq!(brief.contains(word), *ok, "{what}: {brief}");
    }
    assert!(
        brief.contains(&format!("Comments left out: {bad}")),
        "{brief}"
    );
}

// ---- 16. The questions as sent ------------------------------------------------------------------

#[test]
fn the_questions_name_the_host_the_repository_and_every_issue() {
    let org = Org::new("sent");
    for n in 1..=30 {
        org.put(n, "Text.");
    }
    org.comment(30, "C1", "Edited.", user(ME), Some(edits(&[user(ME)])));
    let id = org.range(json!({"takes": "label:bug"}));
    org.read(id, 0);
    for n in 1..=30 {
        assert_eq!(org.why(id, n), admitted(), "#{n}");
    }
    let calls = org.calls();
    let account: Vec<_> = calls
        .iter()
        .filter(|c| c.last().unwrap() == "user")
        .collect();
    assert_eq!(account, [&["api", "--hostname", "github.com", "user"]]);
    let asked: Vec<_> = calls.iter().filter(|c| c[1] == "graphql").collect();
    let mut numbers = Vec::new();
    let mut comments = Vec::new();
    for c in &asked {
        assert_eq!(c[..5], ["api", "graphql", "--hostname", "github.com", "-f"]);
        let query = c[5].strip_prefix("query=").unwrap();
        let has = |fields: &[&str]| {
            for f in fields {
                assert!(query.contains(f), "{f} is not in {query}");
            }
        };
        has(&[
            "lastEditedAt",
            "userContentEdits(first:100){totalCount pageInfo{hasNextPage} nodes{editor{__typename ... on User{databaseId}}}}",
        ]);
        if let Some(rest) = c[6..].strip_prefix(&[
            "-f".to_string(),
            "owner=o".to_string(),
            "-f".to_string(),
            "name=sent".to_string(),
        ]) {
            has(&[
                "issueOrPullRequest(number:$n0)",
                "... on Issue{number author{__typename ... on User{databaseId}}",
                "timelineItems(first:100,itemTypes:[RENAMED_TITLE_EVENT]){totalCount pageInfo{hasNextPage} nodes{... on RenamedTitleEvent{actor{__typename ... on User{databaseId}}}}}",
                "comments(first:100){nodes{id author{__typename ... on User{databaseId}} lastEditedAt}}",
            ]);
            assert!(rest.len() <= 50, "more than 25 Issues at once: {rest:?}");
            for (i, two) in rest.chunks(2).enumerate() {
                assert_eq!(two[0], "-F");
                let n = two[1].strip_prefix(&format!("n{i}=")).unwrap();
                numbers.push(n.parse::<i64>().unwrap());
            }
        } else {
            has(&["nodes(ids:$ids)", "... on IssueComment{id"]);
            comments.extend(c[6..].iter().filter(|a| *a != "-f").cloned());
        }
    }
    numbers.sort_unstable();
    numbers.dedup();
    assert_eq!(numbers, (1..=30).collect::<Vec<_>>());
    assert_eq!(comments, ["ids[]=C1"]);
    for c in calls.iter().filter(|c| c[0] != "api") {
        let at = c.iter().position(|a| a == "--repo").unwrap();
        assert_eq!(c[at + 1], "github.com/o/sent", "{c:?}");
    }
}
