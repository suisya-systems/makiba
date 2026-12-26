//! Issue 838 (follow-up of Issue 711): a range that holds a candidate left out as
//! `goal_clause_unreadable` at its end, and the range's own records before that reason.
//!
//! Issue 711 made the range's read leave out an Issue whose `## Goal clause` section names no
//! clause it can read (a bare `G2 ...` line, not the list line `- G2 ...`), as
//! `goal_clause_unreadable (<the line>)`. Such a candidate holds the range open: it counts in
//! `left_inside` (so a budget end names it in its stop for the person) and keeps `fill` from
//! ending the range `used_up`. The range's own records come first: a candidate dispatched or
//! skipped in the range reads `dispatched <task>` or `skipped`, and a skipped one does not hold
//! the range open.
//!
//! No daemon runs: each test opens a state of its own with a project of its own (GitHub
//! `o/<slug>`), the person's and the secretary's keys and a door on the stand-in base. The read
//! is the belt's own pass with `gh` a stand-in script answering from files, and `fill` is called
//! from the library, so no test reaches the network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt, read_ranges};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait is for a record of the ledger.
const WAIT: Duration = Duration::from_secs(60);

/// `gh issue|pr list --repo github.com/<o>/<n> --state <s> ...`: the file `<what>-<state>.json`
/// of the repository's folder, else `[]`; `gh issue|pr view <n> ...`: the file `<what>-<n>.json`,
/// else a failure. Anything else is refused.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
num=
case "$what" in
  "issue list"|"pr list") ;;
  "issue view"|"pr view") num=$1; shift ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
repo=; state=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit|--json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
if [ -n "$num" ]; then
  f="$dir/${what%% *}-$num.json"
  if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
else
  f="$dir/${what%% *}-$state.json"
  if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share: the stand-in and its answers, the clones and the workplaces.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in ["answers", "goals", "repos", "workers", "docs"] {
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
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
            // An active range is read again every 300 ms, so a changed answer is read soon.
            std::env::set_var(belt::READ_INTERVAL_ENV, "300");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

const BARE: &str = "G2 The flow of work does not wait for the person's turn";

/// An open Issue whose `## Goal clause` section holds `goal_line`.
fn issue(number: i64, goal_line: &str) -> Value {
    json!({"number": number, "title": format!("Issue {number}"),
           "body": format!("Something to do.\n\n## Goal clause\n\n{goal_line}\n"),
           "labels": [], "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
    answers: PathBuf,
}

impl Org {
    /// A state with project `slug` (GitHub `o/<slug>`), whose open Issues are `issues`.
    fn new(slug: &str, issues: &[Value]) -> Org {
        let home = init();
        let answers = home.join("answers").join(format!("o_{slug}"));
        std::fs::create_dir_all(&answers).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        let org = Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
            secretary,
            slug: slug.into(),
            answers,
        };
        org.answer_open(issues);
        org
    }

    /// The open Issues the stand-in answers, replaced whole by a rename, so that no reader sees
    /// a part of the file.
    fn answer_open(&self, issues: &[Value]) {
        let part = self.answers.join("issue-open.json.part");
        std::fs::write(&part, Value::Array(issues.to_vec()).to_string()).unwrap();
        std::fs::rename(&part, self.answers.join("issue-open.json")).unwrap();
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn secretary(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), "range", args, None, true)
    }

    /// The secretary proposes a range of `issues` with `at_once` 1 and `budget_tasks` `budget`.
    fn propose(&self, issues: &[i64], budget: i64) -> i64 {
        self.secretary(
            json!({"action": "propose", "project": self.slug, "issues": issues,
                              "at_once": 1, "budget_tasks": budget,
                              "brief_head": "The brief of the range."}),
        )
        .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    /// The person approves range `id` on read `read`, under makibad's mode.
    fn approve(&self, id: i64, read: i64) {
        let v = self
            .door
            .handle(
                Some(&self.person),
                "range",
                json!({"action": "approve", "id": id, "read": read,
                       "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"));
        assert_eq!(v["status"], json!("active"), "{v}");
    }

    /// The id of range `id`'s newest complete read newer than event `after`, if any.
    fn read_after(&self, id: i64, after: i64) -> Option<i64> {
        self.conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_read' AND id > ?2
                   AND json_extract(payload_json, '$.range_id') = ?1
                   AND json_extract(payload_json, '$.complete') = 1",
                params![id, after],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The belt's passes run until range `id` has a complete read newer than event `after`.
    fn read(&self, belt: &mut Belt, id: i64, after: i64) -> i64 {
        let start = Instant::now();
        loop {
            self.w
                .transaction(|w| belt.pass(w))
                .unwrap_or_else(|e| panic!("pass: {e:?}"));
            if let Some(read) = self.read_after(id, after) {
                return read;
            }
            assert!(start.elapsed() < WAIT, "range {id} was not read");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The id of the newest event.
    fn newest(&self) -> i64 {
        self.conn()
            .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    /// The range `id` on the read surface.
    fn range(&self, id: i64) -> Value {
        read_ranges(&self.conn())
            .unwrap()
            .into_iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("range {id} not listed"))
    }

    /// The range's `status` and `ended_reason`.
    fn state(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, ended_reason FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn fill(&self) {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    /// The (range, issue) of each `belt_dispatched`, oldest first.
    fn dispatched(&self) -> Vec<(i64, i64)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(payload_json, '$.range_id'), json_extract(payload_json, '$.issue')
                 FROM events WHERE kind = 'belt_dispatched' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn left_out_why(range: &Value, n: i64) -> Value {
    range["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("no candidates[]: {range}"))
        .iter()
        .find(|c| c["issue"] == json!(n))
        .unwrap_or_else(|| panic!("no candidate {n}: {range}"))["left_out_why"]
        .clone()
}

/// A range whose `budget_tasks` is spent while #41 is left out as `goal_clause_unreadable` ends
/// `budget_tasks`, and its stop for the person names #41 as left inside; before the budget is
/// spent, `fill` does not end it `used_up`.
#[test]
fn a_budget_end_names_an_unreadable_goal_clause_candidate_left_inside() {
    // Issue 1776: a read that admits no Issue is not approved, so #42 is admitted beside #41.
    let org = Org::new(
        "budgetend",
        &[issue(41, BARE), issue(42, &format!("- {BARE}"))],
    );
    let id = org.propose(&[41, 42], 2);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let draft = org.read(&mut belt, id, 0);
    let since = org.newest();
    org.approve(id, draft);
    org.read(&mut belt, id, since);
    let range = org.range(id);
    assert_eq!(
        left_out_why(&range, 41),
        json!(format!("goal_clause_unreadable ({BARE})")),
        "{range}"
    );

    // The budget not spent: the candidate holds the range open.
    org.fill();
    assert_eq!(org.state(id), ("active".into(), None));

    // The run of #42 closes, and another closed run of the range spends its budget: the range
    // ends, and its stop names #41.
    org.w
        .conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
            [format!("r{id}-42")],
        )
        .unwrap();
    let task = format!("r{id}-6");
    org.w
        .upsert_run(&RunUpsert {
            task_id: &task,
            project_slug: &org.slug,
            title: Some("Six"),
            status: Some("completed"),
            issue_refs: Some(&[&format!("{}#6", org.slug)]),
            ..Default::default()
        })
        .unwrap();
    org.w
        .conn()
        .execute(
            "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
            params![task, id],
        )
        .unwrap();
    org.fill();
    assert_eq!(org.state(id), ("ended".into(), Some("budget_tasks".into())));
    let question: Option<String> = org
        .conn()
        .query_row(
            "SELECT question FROM pending
             WHERE json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.stop_line') = 'budget'",
            [id],
            |r| r.get(0),
        )
        .ok();
    let question = question.unwrap_or_else(|| panic!("no budget stop for range {id}"));
    assert!(
        question.contains("Left inside it: #41."),
        "the stop names #41: {question}"
    );
}

/// #41, with an unreadable goal clause line, skipped by the secretary in the draft reads
/// `skipped`, not `goal_clause_unreadable`, before and after the approval, and does not hold the
/// range open: `fill` ends it `used_up`.
#[test]
fn a_skipped_candidate_with_an_unreadable_goal_clause_line_reads_skipped() {
    // Issue 1776: a read that admits no Issue is not approved, so #42 is admitted beside #41.
    let org = Org::new(
        "skipped",
        &[issue(41, BARE), issue(42, &format!("- {BARE}"))],
    );
    let id = org.propose(&[41, 42], 2);
    org.secretary(json!({"action": "skip", "id": id, "issue": 41, "reason": "not this time"}))
        .unwrap_or_else(|e| panic!("skip #41: {e:?}"));
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let draft = org.read(&mut belt, id, org.newest());
    let range = org.range(id);
    assert_eq!(left_out_why(&range, 41), json!("skipped"), "{range}");

    let since = org.newest();
    org.approve(id, draft);
    org.read(&mut belt, id, since);
    let range = org.range(id);
    assert_eq!(left_out_why(&range, 41), json!("skipped"), "{range}");
    org.w
        .conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
            [format!("r{id}-42")],
        )
        .unwrap();
    org.fill();
    assert_eq!(org.state(id), ("ended".into(), Some("used_up".into())));
    assert_eq!(org.dispatched(), vec![(id, 42)], "#41 is not dispatched");
}

/// #41, dispatched in the range while its goal clause line read `- G2 ...`, reads
/// `dispatched r<id>-41` once its line turns into a bare `G2 ...`, not `goal_clause_unreadable`.
#[test]
fn a_dispatched_candidate_whose_goal_clause_line_turned_unreadable_reads_dispatched() {
    let org = Org::new("dispatched", &[issue(41, &format!("- {BARE}"))]);
    let id = org.propose(&[41], 1);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let draft = org.read(&mut belt, id, 0);
    let since = org.newest();
    org.approve(id, draft);
    org.read(&mut belt, id, since);
    let start = Instant::now();
    while !org.dispatched().contains(&(id, 41)) {
        assert!(
            start.elapsed() < WAIT,
            "#41 was not dispatched: {:?}, {}",
            org.dispatched(),
            org.range(id)
        );
        org.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        std::thread::sleep(Duration::from_millis(20));
    }

    // A read still under way would record the old line: the belt is dropped first (its reads are
    // stopped, not recorded), and a new one reads the changed answer.
    drop(belt);
    org.answer_open(&[issue(41, BARE)]);
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let since = org.newest();
    let read = org.read(&mut belt, id, since);
    let body: String = org
        .conn()
        .query_row(
            "SELECT body FROM range_candidates WHERE range_id = ?1 AND read_id = ?2 AND issue = 41",
            params![id, read],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("no candidate 41 in read {read}: {e:?}"));
    assert!(
        body.contains(&format!("\n{BARE}\n")),
        "the read after the change saw the bare line: {body}"
    );
    let range = org.range(id);
    assert_eq!(
        left_out_why(&range, 41),
        json!(format!("dispatched r{id}-41")),
        "{range}"
    );
}
