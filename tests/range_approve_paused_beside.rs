//! Issue 798: a range approval also replaces every paused range of the project, and a `replaces`
//! the approval ignored is not in the approved range's chain (goal G2: the flow of work does not
//! wait for the person's turn).
//!
//! - B and C both name active A in `replaces`; B is approved (A ends replaced) and paused; C is
//!   approved: A is ignored (it has ended), B ends as `replaced`, and B's runs (and A's, which B
//!   replaced) count against C's `at_once` (`slots.in_range` of the read surface).
//! - An approval with no `replaces` ends every `active` and `paused` range of the project as
//!   `replaced`, and only of that project.
//! - A `replaces` naming an approved range that another range replaced, ignored at the approval,
//!   does not bring that range's runs into the approved range's count.
//! - A `replaces` naming a draft that the range's own proposal ended stays in the chain, but the
//!   draft's skips are not the approved range's (Issue 1179: a skip is the range's own).
//!
//! No daemon runs: each test opens a state of its own with projects `p` and `q`, the person's and
//! the secretary's keys and a door on the stand-in base, seeds the ranges, and acts through the
//! door as `makiba range` sends it.

use makiba::base::stub::Stub;
use makiba::daemon::belt::read_ranges;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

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
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.ensure_project("q", None, Some("https://github.com/o/q"))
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

    /// A range of project `slug` at `status` (`proposed`, `active`, `paused`, or `ended` with
    /// `ended_reason` `reason`), naming `replaces`, with `at_once` 4.
    fn range(&self, slug: &str, status: &str, reason: Option<&str>, replaces: Option<i64>) -> i64 {
        let approved = status != "proposed";
        let project: i64 = self
            .w
            .conn()
            .query_row("SELECT id FROM projects WHERE slug = ?1", [slug], |r| {
                r.get(0)
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, replaces, status, ended_reason, approval_mode,
                                     approved_by, approved_at, ended_at)
                 VALUES (?1, '[5]', 4, 4, 'Do it.', 'secretary', ?2, ?3, ?4,
                         CASE WHEN ?5 THEN 'human' END, CASE WHEN ?5 THEN 'person' END,
                         CASE WHEN ?5 THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END,
                         CASE WHEN ?4 IS NOT NULL THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
                params![project, replaces, status, reason, approved],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// A run of range `range` of project `slug` at work (`in_use`).
    fn run(&self, task: &str, slug: &str, range: i64) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: slug,
                title: Some("A task"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
                params![task, range],
            )
            .unwrap();
    }

    /// The secretary acts on a range of `p` through the door.
    fn secretary(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), "range", args, None, true)
    }

    /// The secretary proposes a draft of `p` through the door, naming `replaces`.
    fn propose(&self, replaces: Option<i64>) -> i64 {
        self.secretary(
            json!({"action": "propose", "project": "p", "issues": [5], "at_once": 4,
                              "budget_tasks": 4, "brief_head": "Do it.", "replaces": replaces}),
        )
        .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    /// The person approves range `id` on its newest complete read, under makibad's mode.
    fn approve(&self, id: i64) -> Value {
        let read = self
            .w
            .append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": id, "complete": true, "through": 0})),
                ..Default::default()
            })
            .unwrap();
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

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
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

    /// The runs that count against range `id`'s `at_once`, as the read surface shows them.
    fn in_range(&self, id: i64) -> i64 {
        let all = read_ranges(&self.conn()).unwrap();
        let r = all
            .iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("range {id} not read: {all:?}"));
        r["slots"]["in_range"]
            .as_i64()
            .unwrap_or_else(|| panic!("no slots: {r}"))
    }

    /// The ranges of the project `slug` that are `active`.
    fn active(&self, slug: &str) -> Vec<i64> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT g.id FROM ranges g JOIN projects p ON p.id = g.project_id
                 WHERE p.slug = ?1 AND g.status = 'active' ORDER BY g.id",
            )
            .unwrap();
        q.query_map([slug], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn ended_replaced(org: &Org, id: i64) {
    assert_eq!(
        org.state(id),
        ("ended".to_string(), Some("replaced".to_string())),
        "range {id}"
    );
}

fn ids(v: &Value) -> Vec<i64> {
    let mut all: Vec<i64> = v
        .as_array()
        .unwrap_or_else(|| panic!("not a list: {v}"))
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect();
    all.sort();
    all
}

/// The Issue's case: B and C both name active A; B is approved and paused; C's approval ignores
/// A, ends B as replaced, and counts B's run and A's (which B replaced) against C.
#[test]
fn approving_c_replaces_the_paused_b_that_replaced_a() {
    let org = Org::new();
    let a = org.range("p", "active", None, None);
    org.run("t-a", "p", a);
    let b = org.propose(Some(a));
    let c = org.propose(Some(a));
    let v = org.approve(b);
    assert_eq!(ids(&v["replaced"]), vec![a], "{v}");
    ended_replaced(&org, a);
    org.secretary(json!({"action": "pause", "id": b, "reason": "a pause"}))
        .unwrap_or_else(|e| panic!("pause {b}: {e:?}"));
    assert_eq!(org.state(b).0, "paused");
    org.run("t-b", "p", b);
    let v = org.approve(c);
    assert_eq!(ids(&v["replaced"]), vec![b], "{v}");
    assert_eq!(v["replaces_ignored"], json!(a), "{v}");
    ended_replaced(&org, b);
    assert_eq!(org.active("p"), vec![c]);
    assert_eq!(org.in_range(c), 2, "B's run, and A's through B");
}

/// An approval with no `replaces` beside an active range and two paused ones ends all three as
/// replaced and counts their runs; a paused range of another project stays paused.
#[test]
fn an_approval_replaces_every_paused_range_of_the_project() {
    let org = Org::new();
    let a = org.range("p", "active", None, None);
    let p1 = org.range("p", "paused", None, None);
    let p2 = org.range("p", "paused", None, None);
    let other = org.range("q", "paused", None, None);
    org.run("t-a", "p", a);
    org.run("t-p1", "p", p1);
    org.run("t-p2", "p", p2);
    let d = org.range("p", "proposed", None, None);
    let v = org.approve(d);
    assert_eq!(ids(&v["replaced"]), vec![a, p1, p2], "{v}");
    for id in [a, p1, p2] {
        ended_replaced(&org, id);
    }
    assert_eq!(org.state(other), ("paused".to_string(), None));
    assert_eq!(org.active("p"), vec![d]);
    assert_eq!(org.in_range(d), 3);
}

/// A ended replaced by B, which the person then ended; C, naming A, is approved: A is ignored and
/// its run does not count against C.
#[test]
fn an_ignored_replaces_is_not_in_the_chain() {
    let org = Org::new();
    let a = org.range("p", "ended", Some("replaced"), None);
    org.run("t-a", "p", a);
    let _b = org.range("p", "ended", Some("person"), Some(a));
    let c = org.range("p", "proposed", None, Some(a));
    let v = org.approve(c);
    assert_eq!(v["replaces_ignored"], json!(a), "{v}");
    assert_eq!(org.in_range(c), 0, "A's run is not C's");
}

/// A draft D with #5 skipped; E, naming D, ends D at its proposal; E's approval ignores D (it has
/// ended), and D's skip is not E's (Issue 1179): skipping #5 in E is accepted.
#[test]
fn a_draft_ended_by_the_proposal_does_not_pass_its_skips_on() {
    let org = Org::new();
    let d = org.propose(None);
    org.secretary(json!({"action": "skip", "id": d, "issue": 5, "reason": "not now"}))
        .unwrap_or_else(|e| panic!("skip in {d}: {e:?}"));
    let e = org.propose(Some(d));
    ended_replaced(&org, d);
    let v = org.approve(e);
    assert_eq!(v["replaces_ignored"], json!(d), "{v}");
    let v = org
        .secretary(json!({"action": "skip", "id": e, "issue": 5, "reason": "again"}))
        .unwrap_or_else(|e| panic!("#5 was skipped in D only: {e:?}"));
    assert_eq!(v["skipped"], json!(true), "{v}");
}
