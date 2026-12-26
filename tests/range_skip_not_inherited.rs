//! Issue 1179: a skip made in a range is that range's own; a range that replaces it reads the
//! Issue afresh (goal G2: the flow of work does not wait for the person's turn).
//!
//! On 2026-12-01 an Issue skipped in an approved range A stayed skipped in the range B that
//! replaced A and listed the same Issue: B's read left it out as `skipped`, nothing was
//! dispatched, and B ended `used_up` with no task. Each place that asks "was it skipped?" read
//! the skips of every range B replaced. Now:
//!
//! - B's read after its approval admits the Issue, and the belt dispatches it in B.
//! - The secretary may skip the Issue in B (it was refused as "skipped already").
//! - A budget end of B with the Issue still inside names it in the stop for the person.
//!
//! No daemon runs: each test opens a state of its own with project `p` (GitHub `o/p`), the
//! person's and the secretary's keys and a door on the stand-in base. A is a range the person
//! approved and then paused (a paused range is not read, so A dispatches nothing of its own). The
//! secretary skips #5 in A and proposes B naming A in `replaces`; the person approves B, which
//! ends A as `replaced`. The read is the belt's own pass with `gh` a stand-in script answering
//! from files, so no test reaches the network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt, read_ranges};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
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

/// The folder the tests share: the stand-in and its answers (#5 open in `o/p`), the clones and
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
        let five = json!({"number": 5, "title": "Five", "body": "Do five.", "labels": [],
                          "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
                          "updatedAt": "2026-11-01T00:00:00Z", "comments": []});
        std::fs::write(
            root.join("answers/o_p/issue-open.json"),
            json!([five]).to_string(),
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
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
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

    fn event(&self, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap()
    }

    fn secretary(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), "range", args, None, true)
    }

    /// Range A of [5], approved by the person and paused, with #5 skipped in it by the
    /// secretary; then B, proposed by the secretary with [5], `at_once` 2 and `budget_tasks`
    /// `budget`, naming A in `replaces`. Their ids.
    fn a_skip_and_its_replacement(&self, budget: i64) -> (i64, i64) {
        let project: i64 = self
            .w
            .conn()
            .query_row("SELECT id FROM projects WHERE slug = 'p'", [], |r| r.get(0))
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES (?1, '[5]', 1, 1, 'The old brief.', 'secretary', 'paused', 'human',
                         'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [project],
            )
            .unwrap();
        let a = self.w.conn().last_insert_rowid();
        self.event("range_approved", json!({"range_id": a}));
        self.secretary(json!({"action": "skip", "id": a, "issue": 5,
                              "reason": "the brief no longer fits"}))
            .unwrap_or_else(|e| panic!("skip #5 in A: {e:?}"));
        let b = self
            .secretary(
                json!({"action": "propose", "project": "p", "issues": [5], "at_once": 2,
                              "budget_tasks": budget, "brief_head": "The rewritten brief.",
                              "replaces": a}),
            )
            .unwrap_or_else(|e| panic!("propose B: {e:?}"))["id"]
            .as_i64()
            .unwrap();
        (a, b)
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

/// The Issue's case: B's read after its approval admits #5, and the belt dispatches it in B.
#[test]
fn a_range_that_replaces_a_skip_reads_the_issue_afresh_and_dispatches_it() {
    let org = Org::new();
    let (a, b) = org.a_skip_and_its_replacement(1);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let draft = org.read(&mut belt, b, 0);
    let approved = org.approve(b, draft);
    assert_eq!(approved["replaced"], json!([a]), "{approved}");
    assert_eq!(org.state(a), ("ended".into(), Some("replaced".into())));

    let since = org.newest();
    org.read(&mut belt, b, since);
    let range = org.range(b);
    let c = candidate(&range, 5);
    assert_eq!(
        c["admitted"],
        json!(true),
        "#5 is read afresh in B: {range}"
    );
    assert_eq!(c["left_out_why"], Value::Null, "{range}");
    let start = Instant::now();
    while !org.dispatched().contains(&(b, 5)) {
        assert!(
            start.elapsed() < WAIT,
            "#5 was not dispatched in B: {:?}, {}",
            org.dispatched(),
            org.range(b)
        );
        org.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// B approved: the secretary may skip #5 in B; the skip in A is not B's.
#[test]
fn a_skip_in_the_replaced_range_does_not_refuse_a_skip_in_the_new_one() {
    let org = Org::new();
    let (_a, b) = org.a_skip_and_its_replacement(1);
    let read = org.event(
        "range_read",
        json!({"range_id": b, "complete": true, "through": 0}),
    );
    org.approve(b, read);
    let v = org
        .secretary(json!({"action": "skip", "id": b, "issue": 5, "reason": "not in B either"}))
        .unwrap_or_else(|e| panic!("skip #5 in B: {e:?}"));
    assert_eq!(v["skipped"], json!(true), "{v}");
}

/// B, with `budget_tasks` 1 spent on a closed run of #6 and #5 admitted by its read, ends
/// `budget_tasks`, and its stop for the person names #5 as left inside.
#[test]
fn a_budget_end_names_an_issue_skipped_only_in_the_replaced_range() {
    let org = Org::new();
    let (_a, b) = org.a_skip_and_its_replacement(1);
    let read = org.event(
        "range_read",
        json!({"range_id": b, "complete": true, "through": 0}),
    );
    org.approve(b, read);
    let approval: i64 = org
        .conn()
        .query_row(
            "SELECT max(id) FROM events WHERE kind = 'range_approved'
               AND json_extract(payload_json, '$.range_id') = ?1",
            [b],
            |r| r.get(0),
        )
        .unwrap();
    let read = org.event(
        "range_read",
        json!({"range_id": b, "complete": true, "through": approval,
               "activation": approval, "candidate_refs": ""}),
    );
    org.w
        .conn()
        .execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                           admitted)
             VALUES (?1, ?2, 0, 5, 'Five', 'Do five.', 1)",
            params![b, read],
        )
        .unwrap();
    let task = format!("r{b}-6");
    org.w
        .upsert_run(&RunUpsert {
            task_id: &task,
            project_slug: "p",
            title: Some("Six"),
            status: Some("completed"),
            issue_refs: Some(&["p#6"]),
            ..Default::default()
        })
        .unwrap();
    org.w
        .conn()
        .execute(
            "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
            params![task, b],
        )
        .unwrap();
    org.w
        .transaction(|w| belt::fill(w, "fake"))
        .unwrap_or_else(|e| panic!("fill: {e:?}"));
    assert_eq!(org.state(b), ("ended".into(), Some("budget_tasks".into())));
    let c = org.conn();
    let question: Option<String> = c
        .query_row(
            "SELECT question FROM pending
             WHERE json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.stop_line') = 'budget'",
            [b],
            |r| r.get(0),
        )
        .ok();
    let question = question.unwrap_or_else(|| panic!("no budget stop for range {b}"));
    assert!(
        question.contains("Left inside it: #5."),
        "the stop names #5: {question}"
    );
}
