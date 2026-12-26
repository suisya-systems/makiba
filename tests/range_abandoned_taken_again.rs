//! Issue 1411: an Issue whose run in a replaced range was abandoned is taken again by the range
//! that replaces it (goal G2: the flow of work does not wait for the person's turn).
//!
//! Range 116 replaced range 115, whose runs of two Issues had been abandoned. The read the person
//! approved admitted both; the next read left them out as `dispatched <task>` and they never ran.
//!
//! No daemon runs: each test opens a state of its own with project `p` (GitHub `o/p`), the
//! person's and the secretary's keys and a door on the stand-in base. The belt's own passes read
//! (`gh` is a stand-in script answering from files) and dispatch; the runs' ends are written to
//! the ledger. The person pauses A before its runs end, so that A waits to be replaced.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt, read_ranges};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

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

/// The folder the tests share: the stand-in and its answers (#5 to #8 open in `o/p`), the clones and
/// the workplaces.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in ["answers/o_p", "goals", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let open: Vec<Value> = (5..=8)
            .map(|n| {
                json!({"number": n, "title": format!("Issue {n}"), "body": "Do it.",
                       "labels": [], "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
                       "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
            })
            .collect();
        std::fs::write(
            root.join("answers/o_p/issue-open.json"),
            json!(open).to_string(),
        )
        .unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "8");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
            secretary,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn secretary(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), "range", args, None, true)
    }

    /// The secretary proposes a range of `issues`, replacing `replaces`. Its id.
    fn propose(&self, issues: &[i64], replaces: Option<i64>) -> i64 {
        let mut args = json!({"action": "propose", "project": "p", "issues": issues,
                              "at_once": 4, "budget_tasks": 4, "brief_head": "Build it."});
        if let Some(a) = replaces {
            args["replaces"] = json!(a);
        }
        self.secretary(args)
            .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    /// Range A of `issues`, approved, every Issue dispatched, then paused by the person.
    fn a(&self, belt: &mut Belt, issues: &[i64]) -> i64 {
        let a = self.propose(issues, None);
        let read = self.read(belt, a, 0);
        self.approve(a, read);
        let since = self.newest();
        self.read(belt, a, since);
        self.until(belt, "A dispatches", |o| {
            issues.iter().all(|n| o.dispatched().contains(&(a, *n)))
        });
        self.door
            .handle(
                Some(&self.person),
                "range",
                json!({"action": "pause", "id": a, "reason": "to be replaced"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pause A: {e:?}"));
        a
    }

    /// Range B of `issues` replaces A: proposed, read, approved, read again.
    fn b(&self, belt: &mut Belt, a: i64, issues: &[i64]) -> i64 {
        let b = self.propose(issues, Some(a));
        let read = self.read(belt, b, 0);
        let approved = self.approve(b, read);
        assert_eq!(approved["replaced"], json!([a]), "{approved}");
        assert_eq!(self.state(a), ("ended".into(), Some("replaced".into())));
        let since = self.newest();
        self.read(belt, b, since);
        b
    }

    /// The run of `issue` in `range` closes with `status`, its pull request landed when `merged`.
    fn close(&self, range: i64, issue: i64, status: &str, merged: bool) {
        let task = format!("r{range}-{issue}");
        let n = self
            .w
            .conn()
            .execute(
                "UPDATE runs SET status = ?2 WHERE task_id = ?1",
                params![task, status],
            )
            .unwrap();
        assert_eq!(n, 1, "no run {task}");
        for kind in ["pr_merged", "run_closed"] {
            if kind == "run_closed" || merged {
                self.w
                    .append_event(&NewEvent {
                        kind,
                        actor: Some("makibad"),
                        payload: Some(&json!({"status": status})),
                        run_task_id: Some(&task),
                        ..Default::default()
                    })
                    .unwrap();
            }
        }
    }

    fn pass(&self, belt: &mut Belt) {
        self.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    /// The belt's passes run until `done` holds.
    fn until(&self, belt: &mut Belt, what: &str, done: impl Fn(&Org) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < WAIT, "{what}: {:?}", self.dispatched());
            self.pass(belt);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The person approves range `id` on read `read`, under makibad's mode.
    fn approve(&self, id: i64, read: i64) -> Value {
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
        v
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

fn candidate(range: &Value, n: i64) -> Value {
    range["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("no candidates[]: {range}"))
        .iter()
        .find(|c| c["issue"] == json!(n))
        .cloned()
        .unwrap_or_else(|| panic!("no candidate {n}: {range}"))
}

fn left_out(range: &Value, n: i64) -> Value {
    candidate(range, n)["left_out_why"].clone()
}

fn belt(clones: &tempfile::TempDir) -> Belt {
    Belt::from_env(clones.path().to_path_buf())
}

/// The Issue's case: B admits and dispatches #5, abandoned in A. #6 (open in A), #7 (abandoned,
/// but its pull request landed) and #8 (completed) stay out. B's own run of #5, abandoned, is not
/// started again in B.
#[test]
fn an_issue_abandoned_in_the_replaced_range_is_dispatched_by_the_new_one() {
    let org = Org::new();
    let clones = tempfile::tempdir().unwrap();
    let mut belt = belt(&clones);
    let a = org.a(&mut belt, &[5, 6, 7, 8]);
    org.close(a, 5, "abandoned", false);
    org.close(a, 7, "abandoned", true);
    org.close(a, 8, "completed", true);
    let b = org.b(&mut belt, a, &[5, 6, 7, 8]);
    let range = org.range(b);
    let five = candidate(&range, 5);
    assert_eq!(five["admitted"], json!(true), "#5 is B's to take: {range}");
    assert_eq!(five["left_out_why"], Value::Null, "{range}");
    for n in [6, 7, 8] {
        assert_eq!(
            left_out(&range, n),
            json!(format!("dispatched r{a}-{n}")),
            "{range}"
        );
    }
    org.until(&mut belt, "B dispatches #5", |o| {
        o.dispatched().contains(&(b, 5))
    });

    org.close(b, 5, "abandoned", false);
    let since = org.newest();
    org.read(&mut belt, b, since);
    let range = org.range(b);
    assert_eq!(
        left_out(&range, 5),
        json!(format!("dispatched r{b}-5")),
        "{range}"
    );
    let of_b: Vec<_> = org
        .dispatched()
        .into_iter()
        .filter(|(g, _)| *g == b)
        .collect();
    assert_eq!(of_b, vec![(b, 5)], "B dispatched #5 once and nothing else");
}

/// A's run of #5 is abandoned only after B read it as dispatched: the fill of that close does not
/// end B `used_up`, and B's next read takes #5.
#[test]
fn a_run_abandoned_after_the_new_range_was_read_does_not_end_it() {
    let org = Org::new();
    let clones = tempfile::tempdir().unwrap();
    let mut belt = belt(&clones);
    let a = org.a(&mut belt, &[5]);
    // Issue 1776: a read that admits no Issue is not approved, so #8 is admitted beside #5.
    let b = org.b(&mut belt, a, &[5, 8]);
    assert_eq!(
        left_out(&org.range(b), 5),
        json!(format!("dispatched r{a}-5"))
    );
    org.close(a, 5, "abandoned", false);
    org.w
        .transaction(|w| belt::fill(w, "fake"))
        .unwrap_or_else(|e| panic!("fill: {e:?}"));
    assert_eq!(org.state(b), ("active".into(), None));
    org.until(&mut belt, "B dispatches #5", |o| {
        o.dispatched().contains(&(b, 5))
    });
}

/// The secretary may skip in B an Issue whose run in A was abandoned, and not one A still runs.
#[test]
fn an_issue_abandoned_in_the_replaced_range_may_be_skipped_in_the_new_one() {
    let org = Org::new();
    let clones = tempfile::tempdir().unwrap();
    let mut belt = belt(&clones);
    let a = org.a(&mut belt, &[5, 6]);
    org.close(a, 5, "abandoned", false);
    let b = org.propose(&[5, 6], Some(a));
    let read = org.read(&mut belt, b, 0);
    org.approve(b, read);
    let skip = |n: i64| {
        org.secretary(json!({"action": "skip", "id": b, "issue": n, "reason": "not in B"}))
    };
    skip(5).unwrap_or_else(|e| panic!("skip #5 in B: {e:?}"));
    assert!(skip(6).is_err(), "#6 is at work");
}
